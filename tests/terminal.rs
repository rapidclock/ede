//! Unix pseudo-terminal acceptance tests against the actual executable and kernel termios.
//!
//! These exercise terminal protocols and job control, not a graphical terminal emulator.

/// Unsaved edits after a crash.
#[path = "terminal/crash.rs"]
mod crash;
/// Saving all files of a session.
#[path = "terminal/save_all.rs"]
mod save_all;
/// Logging in to servers from Settings.
#[path = "terminal/ssh.rs"]
mod ssh;
mod support;

use std::{
    fs::File,
    io::{self, Read, Write},
    num::NonZeroU16,
    os::{fd::AsRawFd, unix::process::CommandExt},
    process::{Child, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

use nix::{
    fcntl::{FcntlArg, FdFlag, OFlag, fcntl},
    libc,
    pty::{Winsize, openpty},
    sys::{
        signal::{Signal, kill},
        termios::{self, InputFlags, SetArg, Termios},
    },
    unistd::{Pid, setsid},
};

/// Width argument for `vt100::Screen::rows` that reads every column of the
/// current screen, whatever its width; `rows` stops at the last column.
const ALL_COLUMNS: u16 = u16::MAX;

/// Bytes of raw output quoted in a failure message. The full transcript is
/// saved to a file named in the message; see [`PtyChild::transcript`].
const TRANSCRIPT_TAIL: usize = 4096;

/// How many tabs a session has in the tests of large sessions, unless they need
/// thousands.
const MANY_TABS: usize = 150;

/// Minimize and restore either search mode through real keyboard and mouse input.
#[test]
fn search_minimize_restores_results_and_keeps_editor_focus() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("fruit.txt");
    std::fs::write(
        &file,
        "green apple\napple tree\napple baked\n4\n5\n6\n7\n8\nlast line",
    )
    .unwrap();
    for (shortcut, title) in [(b"\x06", "Find"), (b"\x08", "Find & Replace")] {
        let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&file));
        process.expect_status("Ln 1, Col 1");
        process.send(shortcut);
        process.expect("[−]  [×]");
        process.send(b"apple\r");
        process.expect("1 of 3 matches");
        process.send(b"\x1b[B");
        process.expect_status("Ln 2, Col 1");

        process.click_label("[−]", 1);
        process.expect("[+]  [×]┐");
        process.expect(&format!("┌ {title} ─"));
        process.expect_status("3 matches");
        process.expect_absent("Find:");
        process.send(b"\x1b[B");
        process.expect_status("Ln 3, Col 1");
        process.send(b"\x1b[27u");
        process.expect("[+]  [×]┐");
        process.send(b"\x06");
        process.expect("> 2:1 apple tree");
        process.expect_status("Ln 3, Col 1");
        match title {
            "Find" => process.expect_absent("Replace:"),
            _ => process.expect("Replace:"),
        }
        process.send(b"\t");
        process.expect(">Find: apple");
        process.send(b"\x1b[A\r");
        process.expect("[+]  [×]┐");
        process.resize(40, 8);
        process.expect("[+]  [×]┐");
        process.send(b"\x1b[1;5F");
        process.expect_status("Ln 9, Col 10");
        process.expect_body("last line", support::timeout());
        // The caret's frame can follow the text's: wait for it.
        let deadline = support::deadline();
        while process.parser.screen().cursor_position().0 >= 6 {
            assert!(
                Instant::now() < deadline,
                "the caret stayed under the search window: {:?}",
                process.parser.screen().cursor_position()
            );
            thread::sleep(Duration::from_millis(5));
            process.drain();
        }
        process.click_label("[+]", 1);
        process.expect(">Find: apple");
        process.expect_absent("[+]");
        process.send(b"\x1b[A\r");
        process.expect("[+]  [×]┐");
        process.click_label("[×]", 1);
        process.expect_absent("[+]");
        process.send(shortcut);
        process.expect(">Find: apple");
        process.expect_absent("3 matches");
        process.send(b"\x1b");
        process.expect_absent("Find:");
        process.send(b"\x1bOQ");
        process.expect("Actions (wheel/arrows)");
        process.click_label("Search", 1);
        process.expect("Find & Replace");
        for removed in [
            "Find next",
            "Find previous",
            "Replace next",
            "Replace all",
            "Cancel search",
        ] {
            assert!(!process.parser.screen().contents().contains(removed));
        }
        process.send(b"\x1b");
        process.expect_absent("Actions (wheel/arrows)");
        process.send(b"\x11");
        assert!(process.wait().success());
    }
}

/// A minimized Current tab search never offers rows from an edited or inactive tab.
#[test]
fn search_minimized_marks_changed_revision_and_current_tab_stale() {
    let root = tempfile::tempdir().unwrap();
    let left = root.path().join("left.txt");
    let right = root.path().join("right.txt");
    std::fs::write(&left, "apple left\n").unwrap();
    std::fs::write(&right, "apple right\n").unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [left.as_os_str(), right.as_os_str()],
        None,
        Some(root.path()),
        None,
    );
    process.expect_body("apple left", support::timeout());
    process.expect_status("Ready");
    process.expect_status("Ln 1, Col 1");
    process.send(b"\x06apple\r");
    process.expect("1 of 1 match");
    process.click_label("[−]", 1);
    process.expect_status("1 match");
    process.send(b"x");
    process.expect_body("xapple left", support::timeout());
    process.expect_status("Stale results");
    process.send(b"\x1a\x06");
    process.expect(">Find: apple");
    process.expect_absent("1:1 apple left");
    process.send(b"\r");
    process.expect("1 of 1 match");
    process.click_label("[−]", 1);
    process.expect_status("1 match");
    process.send(b"\x1b[19~");
    process.expect_body("apple right", support::timeout());
    process.expect_status("Stale results");
    process.send(b"\x06");
    process.expect(">Find: apple");
    process.expect_absent("1:1 apple left");
    process.send(b"\x1b");
    process.expect_absent("Find:");
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// A fresh search starts at the first match and gives its arrow keys to the list.
#[test]
fn search_submission_selects_first_and_tabs_between_sections() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("fruit.txt");
    std::fs::write(&file, "green apple\napple tree\napple baked").unwrap();
    for shortcut in [b"\x06", b"\x08"] {
        let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&file));
        process.expect_status("Ln 1, Col 1");
        process.send(b"\x1b[B\x1b[B");
        process.expect_status("Ln 3, Col 1");
        process.send(shortcut);
        process.expect(">Find:");
        process.send(b"apple\r");
        process.expect("1 of 3 matches");
        process.expect_status("Ln 1, Col 7");
        process.send(b"\x1b[B");
        process.expect_status("Ln 2, Col 1");
        process.send(b"\t");
        process.expect(">Find: apple");
        process.send(b"\t\x1b[B");
        process.expect_status("Ln 3, Col 1");
        process.send(b"\x1b[B\x1b[A");
        process.expect_status("Ln 2, Col 1");
        process.send(b"\x1b[Z");
        process.expect(">Find: apple");
        process.send(b"z\r");
        process.expect("No matches");
        process.expect(">Find: applez");
        process.send(b"\x1b");
        process.expect_absent("Options");
        process.send(b"\x11");
        assert!(process.wait().success());
    }
}

/// Search Details has real lines for individual outcomes and a divider above the form.
#[test]
fn search_details_use_separate_lines_and_a_soft_divider() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("fruit.txt");
    std::fs::write(&file, "green apple\napple tree\n").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&file));
    process.expect_status("Ln 1, Col 1");
    process.send(b"\x06apple");
    process.expect(">Find: apple");
    process.click_label("[Find]", 1);
    process.expect("2 matches");
    process.expect("2:1 apple tree");
    let screen: Vec<_> = process.parser.screen().rows(0, ALL_COLUMNS).collect();
    let result = screen
        .iter()
        .position(|row| row.contains("2:1 apple tree"))
        .unwrap();
    assert!(
        screen[result + 1].contains("│─────────"),
        "expected a divider below the last result"
    );
    process.click_label("[Summary]", 1);
    process.expect("Search Details");
    process.expect("fruit.txt · 2 matches · Complete");
    assert!(!process.parser.screen().contents().contains("<U+000A>"));
    process.send(b"\x1b");
    process.expect_absent("Search Details");
    process.expect(">Summary<");
    process.send(b"\x1b");
    process.expect_absent("Options");
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// Browse live search results with arrows and the mouse in the real terminal.
#[test]
fn search_window_browses_occurrences_without_tab() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("fruit.txt");
    std::fs::write(&file, "green apple\napple tree\nbaked apple\n").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&file));
    process.expect_status("Ln 1, Col 1");
    process.send(b"\x06");
    process.expect("Options");
    process.click_label("Options", 1);
    process.expect("[ ] Match Whole Word");
    process.click_label("Options", 1);
    process.expect(">› Options");
    process.send(b"\x1b[Aapple\r");
    process.expect("1 of 3 matches");
    process.click_label("2:1", 1);
    process.expect_status("Ln 2, Col 1");
    process.send(b"\x1b[B");
    process.expect_status("Ln 3, Col 7");
    process.expect("3 of 3 matches");
    process.send(b"\x1b");
    process.expect_absent("Options");
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// Down and Up visit each expanded option in both modes without Tab.
#[test]
fn search_options_use_vertical_arrows() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("fruit.txt");
    std::fs::write(&file, "apple\n").unwrap();
    for (open, to_options) in [(b'\x06', 1), (b'\x08', 3)] {
        let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&file));
        process.expect_status("Ln 1, Col 1");
        process.send(&[open]);
        process.expect("Options");
        process.send(&b"\x1b[B".repeat(to_options));
        process.expect(">› Options");
        process.send(b"\x1b[C\x1b[B\r\x1b[B\r");
        process.expect("[ ] Match case");
        process.expect("[x] Match Whole Word");
        for label in [">Tab<", ">LF<", ">CRLF<", ">Current tab<"] {
            process.send(b"\x1b[B");
            process.expect(label);
        }
        process.send(b"\r");
        process.expect(">Current session<");
        process.send(&b"\x1b[A".repeat(6));
        process.expect(">⌄ Options");
        process.send(b"\x1b[D");
        process.expect(">› Options");
        process.send(b"\x1b");
        process.expect_absent("Options");
        process.send(b"\x11");
        assert!(process.wait().success());
    }
}

/// The workspace preference is bounded, saved, and shared by both bottom-right windows.
#[test]
fn find_match_rows_settings_stepper_controls_both_windows() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("fruit.txt");
    std::fs::write(&file, "apple\n".repeat(15)).unwrap();
    let open = || {
        PtyChild::editor_with_options(
            Some("xterm-256color"),
            [file.as_os_str()],
            None,
            Some(root.path()),
            None,
        )
    };
    let config = root.path().join("ede/config.toml");
    let check_list = |process: &mut PtyChild, rows: usize, close: bool| {
        let last_result = format!("{rows}:1 apple");
        process.expect(&last_result);
        // A PTY read can end part way through a frame: the list's rows are
        // already new while the form below them is still the previous
        // frame's. Wait for a screen on which the whole pane agrees.
        let pane = |process: &PtyChild| -> Result<(), String> {
            let screen: Vec<_> = process.parser.screen().rows(0, ALL_COLUMNS).collect();
            let form = screen
                .iter()
                .position(|row| row.contains("Find:"))
                .ok_or("no Find form")?;
            let last = screen
                .iter()
                .position(|row| row.contains(&last_result))
                .ok_or("no last result")?;
            if last + 1 >= form {
                return Err("result list should be spaced above the form".into());
            }
            if screen[last].find(&last_result).unwrap() < 20 {
                return Err("result list should be in the bottom-right window".into());
            }
            if !screen[21].ends_with('┘') {
                return Err("the window's corner should close row 21".into());
            }
            if screen[22] != "─".repeat(80) {
                return Err("the rule should fill row 22".into());
            }
            if screen
                .iter()
                .any(|row| row.contains(&format!("{}:1 apple", rows + 1)))
            {
                return Err("the list shows more rows than the setting".into());
            }
            Ok(())
        };
        let deadline = support::deadline();
        loop {
            process.drain();
            match pane(process) {
                Ok(()) => break,
                Err(problem) => assert!(
                    Instant::now() < deadline,
                    "{problem}:\n{}",
                    process.parser.screen().contents()
                ),
            }
            thread::sleep(Duration::from_millis(5));
        }
        if close {
            process.send(b"\x1b");
            process.expect_absent("Options");
        }
    };
    let mut process = open();
    process.expect_status("Ln 1, Col 1");
    process.send(b"\x06apple\r");
    check_list(&mut process, 3, true);
    process.send(b"\x1b[15~");
    process.click_label("[Editor]", 1);
    process.expect("[−]  3  [+]");
    process.click_label("Find match rows", 1);
    process.send(&b"\x1b[D".repeat(4));
    process.expect("[−]  1  [+]");
    process.send(&b"\x1b[C".repeat(12));
    process.expect("[−] 10  [+]");
    process.click_label("[−]", 1);
    process.expect("[−]  9  [+]");
    process.click_label("[+]", 1);
    process.expect("[−] 10  [+]");
    assert!(!config.exists());
    process.click_label("[Save]", 1);
    process.expect_status("Settings saved");
    assert!(
        std::fs::read_to_string(config)
            .unwrap()
            .contains("find_match_rows = 10")
    );
    process.send(b"\x1b");
    process.expect_absent("Find match rows");
    process.send(b"\x08\r");
    check_list(&mut process, 10, true);
    process.send(b"\x11");
    assert!(process.wait().success());

    let mut restarted = open();
    restarted.expect_status("Ln 1, Col 1");
    restarted.send(b"\x06apple\r");
    check_list(&mut restarted, 10, true);
    restarted.send(b"\x1b[15~");
    restarted.click_label("[Editor]", 1);
    restarted.click_label("Find match rows", 1);
    restarted.send(&b"\x1b[D".repeat(9));
    restarted.expect("[−]  1  [+]");
    restarted.click_label("[Save]", 1);
    restarted.expect_status("Settings saved");
    restarted.send(b"\x1b");
    restarted.expect_absent("Find match rows");
    restarted.send(b"\x06\r");
    check_list(&mut restarted, 1, false);
    let row = restarted
        .parser
        .screen()
        .rows(0, ALL_COLUMNS)
        .position(|row| row.contains("1:1 apple"))
        .unwrap()
        + 1;
    restarted.send(format!("\x1b[<65;35;{row}M").as_bytes());
    restarted.expect("2:1 apple");
    restarted.expect_status("Ln 1, Col 1");
    restarted.click_label("2:1 apple", 1);
    restarted.expect_status("Ln 2, Col 1");
    restarted.send(b"\x1b");
    restarted.expect_absent("Options");
    restarted.send(b"\x11");
    assert!(restarted.wait().success());
}

/// The end of a dense list is reachable, and scrolling the list never moves the caret.
#[test]
fn search_window_pages_and_replaces_a_deep_match() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("fruit.txt");
    std::fs::write(&file, "apple\n".repeat(60)).unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&file));
    process.expect_status("Ln 1, Col 1");
    process.send(b"\x08apple\r");
    process.expect("1 of 60 matches");
    process.click_label("2:1", 1);
    process.expect_status("Ln 2, Col 1");
    process.send(b"\x1b[F");
    process.expect_status("Ln 60, Col 1");
    process.expect("60 of 60 matches");
    let row = process
        .parser
        .screen()
        .rows(0, ALL_COLUMNS)
        .position(|row| row.contains("60:1"))
        .unwrap()
        + 1;
    process.send(format!("\x1b[<64;35;{row}M").as_bytes());
    process.expect("56:1");
    process.expect_status("Ln 60, Col 1");
    process.click_label("57:1", 1);
    process.expect_status("Ln 57, Col 1");
    process.click_label("[Replace Next]", 1);
    process.expect("Removed · 57:1");
    process.expect_status("Ln 58, Col 1");
    process.expect("57 of 59 matches");
    process.send(b"\x1b");
    process.expect_absent("Options");
    process.send(b"\x1a");
    process.expect_body("apple", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// All-open occurrence navigation can activate a different tab's unsaved text.
#[test]
fn search_window_jumps_to_another_unsaved_tab() {
    let root = tempfile::tempdir().unwrap();
    let left = root.path().join("left.txt");
    let right = root.path().join("right.txt");
    let third = root.path().join("third.txt");
    std::fs::write(&left, "apple left\n").unwrap();
    std::fs::write(&right, "prefix\nright\n").unwrap();
    std::fs::write(&third, "apple third\r\n").unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [left.as_os_str(), right.as_os_str(), third.as_os_str()],
        None,
        Some(root.path()),
        None,
    );
    process.expect_body("apple left", support::timeout());
    process.send(b"\x1b[19~");
    process.expect_body("prefix", support::timeout());
    process.expect_status("Ready");
    process.expect_status("Ln 1, Col 1");
    process.send(b"\x1b[B");
    process.expect_status("Ln 2, Col 1");
    process.send(b"\x1b[200~apple \x1b[201~");
    process.expect_body("apple right", support::timeout());
    process.send(b"\x06");
    // The scope comes up there, and the second click does not change it.
    process.click_label("Options", 2);
    process.expect("[Current tab]");
    process.barrier();
    process.expect("[Current tab]");
    process.click_label_until("[Current tab]", "Current session<");
    process.click_label("Find:", 1);
    process.send(b"apple\r");
    process.expect("1 of 3 matches");
    process.expect_body("apple left", support::timeout());
    process.click_label("1:1 third.txt", 1);
    process.expect_status("2 lines · 13 B │ CRLF │ Plain Text");
    // That tab was not loaded before. Its match is selected once it is, and
    // a click that the list scrolls under is ignored.
    process.expect("3 of 3 matches");
    process.click_label("2:1 right.txt", 1);
    process.expect_body("apple right", support::timeout());
    process.expect_status("Ln 2, Col 1");
    process.expect("2 of 3 matches");
    process.send(b"\x1b");
    process.expect_absent("Options");
    process.send(b"\x1a");
    process.expect_absent("apple");
    process.expect_body("right", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// A compact search shows its result count and keeps list focus across terminal resize.
#[test]
fn search_window_compact_results_survive_resize() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("fruit.txt");
    std::fs::write(&file, "apple\napple\napple\n").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&file));
    process.expect_status("Ln 1, Col 1");
    process.resize(40, 8);
    process.send(b"\x06apple\r");
    process.expect("1 of 3 matches");
    process.expect("[Form]");
    process.send(b"\x1b[B");
    process.expect_status("Ln 2, Col 1");
    process.expect("2 of 3 matches");
    process.resize(80, 24);
    process.expect("Match Whole Word off");
    process.send(b"\t");
    process.expect(">Find:");
    // The compact page already contains matches 2 and 3. Wait for the expanded
    // page before pressing, since a page change invalidates a held click.
    process.expect("1:1 apple");
    process.click_label("3:1 apple", 1);
    process.expect_status("Ln 3, Col 1");
    process.resize(40, 8);
    process.expect("[Form]");
    process.expect("3:1 apple");
    process.send(b"\x1b[A");
    process.expect_status("Ln 2, Col 1");
    process.resize(80, 24);
    process.expect("Match Whole Word off");
    process.send(b"\x1b[B");
    process.expect_status("Ln 3, Col 1");
    process.send(b"\x1b[A");
    process.expect_status("Ln 2, Col 1");
    let last = process
        .parser
        .screen()
        .rows(0, ALL_COLUMNS)
        .position(|row| row.contains("3:1 apple"))
        .unwrap()
        + 1;
    process.send(format!("\x1b[<65;35;{last}M").as_bytes());
    process.resize(40, 8);
    process.expect("[Form]");
    process.expect("2:1 apple");
    process.send(b"\x1b");
    process.expect_absent("[Form]");
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// A compact replacement form keeps its focused field and exposes the results.
#[test]
fn replace_window_pages_controls_and_results_at_minimum_size() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("fruit.txt");
    std::fs::write(&file, "apple\napple\napple\n").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&file));
    process.expect_status("Ln 1, Col 1");
    process.resize(40, 8);
    process.send(b"\x08apple\x1b[Bpear");
    process.expect(">Replace: pear");
    process.resize(80, 24);
    process.expect("Match Whole Word off");
    process.expect(">Replace: pear");
    process.resize(40, 8);
    process.expect_absent("Match Whole Word off");
    process.expect(">Replace: pear");
    process.send(b"\x1b[A\r");
    process.expect("[Form]");
    process.click_label("[Form]", 1);
    process.expect(">Find: apple");
    process.send(b"\x1b[B");
    process.expect(">Replace: pear");
    process.send(b"\r");
    process.expect("1 processed; 1 changed documents");
    process.send(b"\x1b");
    process.expect_absent(">Replace: pear");
    process.send(b"\x13");
    process.expect_status("Saved");
    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        "pear\napple\napple\n"
    );
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// A right-side occurrence stays visible above the fixed lower-right overlay.
#[test]
fn search_jump_reveals_match_above_anchored_window() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("fruit.txt");
    let body = format!("{}{}orchard poirée\n", "plain\n".repeat(40), " ".repeat(60));
    std::fs::write(&file, body).unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&file));
    process.expect_status("Ln 1, Col 1");
    process.send("\x06poirée\r".as_bytes());
    process.expect("1 of 1 match");
    process.expect_status("Ln 41, Col 69");
    let deadline = support::deadline();
    loop {
        process.drain();
        let screen: Vec<_> = process.parser.screen().rows(0, ALL_COLUMNS).collect();
        if let Some(window) = screen.iter().position(|row| row.contains("┌ Find "))
            && screen[..window].iter().any(|row| {
                row.get(60..)
                    .is_some_and(|end| end.contains("orchard poirée"))
            })
        {
            assert!(screen[21].ends_with('┘'));
            assert_eq!(screen[22], "─".repeat(80));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "match covered by the search window: {screen:?}"
        );
        thread::sleep(Duration::from_millis(5));
    }
    process.send(b"\x1b");
    process.expect_absent("Options");
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// A dirty outside dismissal preserves the pending field and requires an explicit choice.
#[test]
fn settings_outside_click_protects_unaccepted_text() {
    let root = tempfile::tempdir().unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        None,
        Some(root.path()),
        None,
    );
    process.resize(40, 8);
    process.expect("New Scratch");
    process.send(b"\x1b[15~");
    process.expect("Show line numbers");
    show_recovery(&mut process, "[Rec]");
    process.send(b"\r\x7f7\x1b[<0;40;8M\x1b[<0;40;8m");
    process.expect(">Keep Editing<");
    process.send(b"\x1b[<0;40;8M\x1b[<0;40;8m");
    process.expect(">Keep Editing<");
    assert!(!root.path().join("ede/config.toml").exists());
    process.send(b"\x1b");
    process.expect("Checkpoint interval (s) 7");
    process.send(b"\x1b[<0;40;8M\x1b[<0;40;8m");
    process.click_label("[Save and Exit]", 1);
    process.expect_status("Settings saved");
    let config = std::fs::read_to_string(root.path().join("ede/config.toml")).unwrap();
    assert!(config.contains("checkpoint_interval_seconds = 7"));
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// Details reads an inactive tab without installing it in the editor.
#[test]
fn tabs_details_preserves_active_document() {
    let root = tempfile::tempdir().unwrap();
    let rust = root.path().join("inactive.rs");
    let text = root.path().join("active.txt");
    std::fs::write(&rust, "fn example() {}\n").unwrap();
    std::fs::write(&text, "active document text\n").unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [rust.as_os_str(), text.as_os_str()],
        None,
        Some(root.path()),
        None,
    );
    process.expect_body("fn example()", support::timeout());
    process.send(b"\x1b[19~");
    process.expect_body("active document text", support::timeout());
    run_action(&mut process, "Tabs", 0);
    process.expect("┌ Tabs — Enter or double-click switches ─");
    process.send(b"\x1b[A");
    process.expect(" active.txt · active ");
    // The highlighted row (inactive.rs) gets the shared cyan bar; the active row does not.
    background_color(&mut process, 5, 12, vt100::Color::Idx(6));
    background_color(&mut process, 6, 12, vt100::Color::Default);
    process.click_label("[Details]", 1);
    process.expect("Language: Rust (Auto)");
    process.expect("Highlighting: analysis runs when the tab is active");
    process.send(b"\x1b");
    process.expect(">Details<");
    // `>Details<` is still drawn beside Tab Details; wait for it to close.
    process.expect_absent("Tab Details");
    process.send(b"\r");
    process.expect("Language: Rust (Auto)");
    process.send(b"\x1b");
    process.expect(">Details<");
    // `>Details<` is still drawn beside Tab Details; wait for it to close.
    process.expect_absent("Tab Details");
    process.send(b"\x1b[<0;80;1M\x1b[<0;80;1m");
    process.expect_absent("┌ Tabs ");
    process.expect_body("active document text", support::timeout());

    let config = root.path().join("ede");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("highlighting.toml"),
        "[files.extensions]\nrs = 'plain'\n",
    )
    .unwrap();
    run_action(&mut process, "Highlighting", 2);
    process.expect_absent("Actions (wheel/arrows)");
    run_action(&mut process, "Tabs", 0);
    process.expect("┌ Tabs ");
    process.send(b"\x1b[A");
    process.click_label("[Details]", 1);
    process.expect("Language: Plain Text (Auto)");
    process.expect("Highlighting: Plain Text");
    process.send(b"\x1b");
    process.expect(">Details<");
    // `>Details<` is still drawn beside Tab Details; wait for it to close.
    process.expect_absent("Tab Details");
    process.send(b"\x1b");
    process.expect_absent("┌ Tabs ");
    process.expect_body("active document text", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// Serve one fixed `200 OK` body on loopback until the test process exits.
fn serve_once_per_connection(body: &'static [u8], content_type: &'static str) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                request.push(byte[0]);
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body);
        }
    });
    port
}

/// A URL argument opens a read-only `@` tab once Remote is enabled, and is
/// refused with a clear message while it is off.
#[test]
fn remote_url_argument_opens_read_only_tab() {
    let port = serve_once_per_connection(b"fn main() {}\n", "text/plain");
    let url = format!("http://127.0.0.1:{port}/src/main.rs");
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("ede")).unwrap();

    let mut disabled = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [std::ffi::OsStr::new(&url)],
        None,
        Some(root.path()),
        None,
    );
    disabled.expect("HTTP(S) is turned off");
    disabled.send(b"\x1b");
    disabled.expect_absent("HTTP(S) is turned off");
    disabled.send(b"\x11");
    assert!(disabled.wait().success());

    std::fs::write(
        root.path().join("ede/config.toml"),
        "[remote]\nenabled = true\nallowed_domains = ['127.0.0.1']\n",
    )
    .unwrap();
    let state = root.path().join("state");
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [std::ffi::OsStr::new(&url)],
        Some(&state),
        Some(root.path()),
        None,
    );
    process.expect("@ main.rs");
    process.expect_body("fn main() {}", support::timeout());
    process.expect_status("Remote | Downloaded · 13 bytes · read-only");
    process.expect("[Refresh]");
    process.expect("[Poll: Off]");
    process.send(b"x");
    process.expect_body("fn main() {}", support::timeout());
    process.expect_absent("xfn main");
    // Quit does not ask: the tab's body is cached and it comes back.
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// A remote tab opened in the default session comes back after a restart with
/// its cached copy and Poll off, and Refresh fetches it again.
#[test]
fn remote_tab_returns_from_its_cache_after_a_restart() {
    let port = serve_once_per_connection(b"fn main() {}\n", "text/plain");
    let url = format!("http://127.0.0.1:{port}/src/main.rs");
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("ede")).unwrap();
    std::fs::write(
        root.path().join("ede/config.toml"),
        "[remote]\nenabled = true\n\n[remote.http]\nallowed_domains = ['127.0.0.1']\n",
    )
    .unwrap();
    let state = root.path().join("state");
    let launch = || {
        PtyChild::editor_with_options(
            Some("xterm-256color"),
            std::iter::empty::<&str>(),
            Some(&state),
            Some(root.path()),
            None,
        )
    };

    let mut process = launch();
    process.expect_status("No open tabs");
    run_action(&mut process, "File", 2);
    process.send(url.as_bytes());
    process.send(b"\r");
    process.expect("@ main.rs");
    process.expect_status("Remote | Downloaded · 13 bytes · read-only");
    process.send(b"\x11");
    assert!(process.wait().success());

    let mut restored = launch();
    restored.expect("@ main.rs");
    restored.expect_body("fn main() {}", support::timeout());
    restored.expect_status("Remote | Cached copy · saved ");
    restored.expect("[Poll: Off]");
    restored.click_label("[Refresh]", 1);
    restored.expect_status("Checked ");
    restored.expect_status("unchanged · 13 bytes");
    restored.send(b"\x11");
    assert!(restored.wait().success());
}

/// Open Remote with an address over HTTP, then Ctrl+S on the remote tab: it asks for a new file,
/// writes the download there, and turns the tab into that editable file,
/// which the session then restores.
#[test]
fn saving_a_remote_tab_switches_it_to_the_local_copy() {
    let port = serve_once_per_connection(b"fn main() {}\n", "text/plain");
    let url = format!("http://127.0.0.1:{port}/src/main.rs");
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("ede")).unwrap();
    std::fs::write(
        root.path().join("ede/config.toml"),
        "[remote]\nenabled = true\n\n[remote.http]\nallowed_domains = ['127.0.0.1']\n",
    )
    .unwrap();
    let state = root.path().join("state");
    let copy = root.path().join("copy.rs");
    let launch = || {
        PtyChild::editor_with_options(
            Some("xterm-256color"),
            std::iter::empty::<&str>(),
            Some(&state),
            Some(root.path()),
            None,
        )
    };
    let mut process = launch();
    process.expect_status("No open tabs");
    run_action(&mut process, "File", 2);
    // The servers below it are those of the user who runs the test: like
    // `ssh`, ede finds ~/.ssh/config through the account, not through HOME.
    process.expect("Pick an SSH server, or type an ssh:// or http(s):// address below");
    process.send(url.as_bytes());
    process.send(b"\r");
    process.expect("@ main.rs");
    process.expect_status("Remote | Downloaded · 13 bytes · read-only");
    process.send(b"\x13");
    process.expect("Save As (new path)");
    process.send(copy.as_os_str().as_encoded_bytes());
    process.send(b"\r");
    process.expect_absent("Save As (new path)");
    process.expect_absent("@ main.rs");
    process.expect("copy.rs");
    process.expect_status("Saved local copy as copy.rs");
    process.expect_absent("[Poll:");
    assert_eq!(std::fs::read(&copy).unwrap(), b"fn main() {}\n");
    // Only the loaded copy names its line endings.
    process.expect_status("LF │ Rust");
    process.send(b"x");
    process.expect_body("xfn main() {}", support::timeout());
    process.expect_status("Ln 1, Col 2");
    process.send(b"\x13");
    process.expect_status("Saved");
    process.send(b"\x11");
    assert!(process.wait().success());
    assert_eq!(std::fs::read(&copy).unwrap(), b"xfn main() {}\n");

    let mut restored = launch();
    restored.expect("copy.rs");
    restored.expect_body("xfn main() {}", support::timeout());
    restored.expect_absent("@ main.rs");
    restored.send(b"\x11");
    assert!(restored.wait().success());
}

/// Parked stream metadata stays live while an ordinary document owns the viewport.
#[test]
fn tab_details_tracks_parked_stream_without_switching() {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("follow.log");
    std::fs::write(&log, "first\n").unwrap();
    let mut process = PtyChild::editor_with_args(
        Some("xterm-256color"),
        [std::ffi::OsStr::new("--follow"), log.as_os_str()],
    );
    process.expect_status("Waiting for more");
    process.send(b"\x0e");
    process.expect_status("Ready");
    process.send(b"active scratch");
    process.expect_body("active scratch", support::timeout());
    process.click_label("[Tabs]", 1);
    process.send(b"\x1b[A");
    process.click_label("[Details]", 1);
    process.expect("Read-only retained history — 6 bytes");
    process.expect_absent("Retry refresh");
    process.expect_absent("Line ending:");
    let mut file = File::options().append(true).open(&log).unwrap();
    file.write_all(b"second\n").unwrap();
    process.expect("Read-only retained history — 13 bytes");
    process.send(b"\x1b");
    process.expect(">Details<");
    // `>Details<` is still drawn beside Tab Details; wait for it to close.
    process.expect_absent("Tab Details");
    process.send(b"\x1b");
    process.expect_absent("┌ Tabs ");
    process.expect_body("active scratch", support::timeout());
    process.send(b"\x11");
    process.expect("discard retained stream history");
    process.send(b"\x1b[Z\r");
    assert!(process.wait().success());
}

/// Settings sections share a draft, and About exposes build and configuration information.
#[test]
fn settings_sections_and_menu_about_at_minimum_size() {
    let root = tempfile::tempdir_in("/tmp").unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        None,
        Some(root.path()),
        None,
    );
    process.resize(40, 8);
    process.expect("New Scratch");
    process.send(b"\x1b[15~");
    process.expect("Show line numbers");
    process.expect_absent("Document limit");
    process.expect_absent("[Config]");
    show_recovery(&mut process, "[Rec]");
    process.send(b"\r\x7fx");
    process.click_label("[Syntax]", 1);
    process.expect("Enter a whole number from 1 to 3600");
    process.send(b"\x7f9");
    process.click_label("[Syntax]", 1);
    process.expect("Document limit");
    process.expect_absent("Checkpoint interval");
    // The compact header scrolls: step past Clip, Rec, Remote, and SSH to Keys.
    process.click_label("›", 4);
    process.expect(">SSH<");
    process.click_label_until("[Keys]", "App commands");
    process.expect("Command");
    process.expect("Shortcut");
    process.expect("App commands");
    process.send(b"\t\x1b[C\x1b[C\x1b[B");
    process.expect("Focused buttons");
    process.expect_absent("controls.activate");
    process.click_label("Activate button", 1);
    process.expect("controls.activate");
    process.click_label("[Replace]", 1);
    process.expect("Type the replacement shortcut");
    process.send(b"\x7f\x7f\x7f\x7f\x7fF10\r");
    process.expect("1/1 F10 (Custom)");
    process.click_label("[Save]", 1);
    process.expect_status("Settings saved");
    let config = std::fs::read_to_string(root.path().join("ede/config.toml")).unwrap();
    assert!(config.contains("checkpoint_interval_seconds = 9"));
    assert!(config.contains("[keybindings.controls]") && config.contains("activate = [\"F10\"]"));
    process.send(b"\x1b\x1bOQ\x1b[F\x1b[C\x1b[B\r");
    process.expect(concat!("ede ", env!("CARGO_PKG_VERSION")));
    process.resize(100, 19);
    process.expect("ede/config.toml");
    process.send(b"\x1b");
    process.expect_absent("About");
    process.send(b"\x1bOQ");
    process.click_label(" Help", 1);
    process.click_label(" About", 1);
    process.expect(concat!("ede ", env!("CARGO_PKG_VERSION")));
    process.send(b"\x1b");
    process.expect_absent("About");
    process.send(b"\x1b[15~");
    process.click_label("[Keyboard Shortcuts]", 1);
    process.expect("Command");
    process.expect("Shortcut");
    process.expect("Files");
    process.expect("Tabs");
    process.expect("While in Settings");
    process.click_label("Focused buttons", 1);
    process.expect("Button actions");
    process.expect("Button navigation");
    process.click_label("Activate button", 1);
    process.expect("1/1 F10 (Custom)");
    process.send(b"\x1b");
    process.expect_absent("controls.activate");
    process.send(b"\x1b");
    process.expect_absent("Shortcut");
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// Full configuration diagnostics are readable when the footer truncates them.
#[test]
fn settings_diagnostic_opens_and_returns_to_settings() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("ede");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("config.toml"),
        "[recovery]\ncheckpoint_interval_seconds = 0\n",
    )
    .unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        None,
        Some(root.path()),
        None,
    );
    process.expect_status("Settings error");
    process.resize(40, 8);
    process.send(b"\x1b[15~");
    // The resize can still be redrawing: repeat the click on the new layout.
    process.click_label_until("[Details]", "Settings Details");
    process.send(b"\x1b[B\x1b[B\x1b[B");
    process.expect("3600");
    process.send(b"\x1b");
    process.expect("Show line numbers");
    process.click_label("›", 5);
    process.expect(">SSH<");
    process.click_label_until("[Keys]", "App commands");
    process.click_label("[›]", 2);
    process.expect("Focused buttons");
    process.click_label("Activate button", 1);
    process.expect("controls.activate");
    process.expect("[Details]");
    process.send(b"\x1b");
    process.expect_absent("controls.activate");
    process.send(b"\x1b");
    process.expect_absent("Shortcut");
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// Search dismissal consumes the first click, even when it lands in editor content.
#[test]
fn search_outside_click_preserves_caret_until_second_click() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("search.txt");
    std::fs::write(&path, "first\nsecond\n").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect_status("Ln 1, Col 1");
    process.send(b"\x06");
    process.expect("Find:");
    let (row, column) = process.label_position("second");
    mouse_clicks(&mut process, column + 2, row, 0, 1);
    process.expect_absent("Find:");
    process.expect_status("Ln 1, Col 1");
    mouse_clicks(&mut process, column + 2, row, 0, 1);
    process.expect_status("Ln 2, Col 3");
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// The editor caret disappears behind an expanded Find window and reappears after resize.
#[test]
fn compact_find_does_not_draw_the_document_caret_over_its_title() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("search.txt");
    std::fs::write(&path, "first\nsecond\n").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect_status("Ln 1, Col 1");
    process.resize(40, 8);
    process.send(b"\x06");
    process.expect(">Find:");
    process.send(b"\x1b[17~\x1b[B"); // Focus the editor, then move down.
    process.expect_status("Ln 2, Col 1");
    process.expect_hidden_cursor();
    process.resize(80, 24);
    process.expect("Match Whole Word off");
    process.expect_visible_cursor((3, DOCUMENT_GUTTER));
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// Settings is reachable through Actions with mouse, keyboard, and its shortcut.
#[test]
fn actions_settings_preserves_menu_focus_at_minimum_size() {
    let root = tempfile::tempdir().unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        None,
        Some(root.path()),
        None,
    );
    process.resize(40, 8);
    process.expect("[Menu] [Quit]");
    process.expect_absent("[Settings]");
    process.send(b"\x1bOQ");
    process.expect("Actions (wheel/arrows)");
    process.send(b"\x1b[<0;3;2M\x1b[<0;3;2m"); // Top-left popup border.
    process.send(b"\x1b[<0;39;1M\x1b[<32;10;3M\x1b[<0;39;1m");
    process.send(b"\x1b[<0;10;3M\x1b[<32;39;1M\x1b[<0;10;3m");
    process.expect("Actions (wheel/arrows)");
    process.send(b"\x1b[<0;39;1M\x1b[<0;39;1m");
    process.expect_absent("Actions (wheel/arrows)");
    process.send(b"\x1bOQ");
    process.expect("Actions (wheel/arrows)");
    process.send(b"\x1b[<0;17;1M\x1b[<0;17;1m");
    process.expect_absent("Actions (wheel/arrows)");
    process.expect_absent("Show line numbers");
    process.click_label("[Menu]", 1);
    process.expect("Actions (wheel/arrows)");
    process.send(&b"\x1b[<65;5;3M".repeat(6));
    process.expect("Reload Settings");
    mouse_clicks(&mut process, 18, 3, 0, 1); // The Settings command column.
    process.expect("Show line numbers");
    mouse_clicks(&mut process, 40, 8, 0, 1);
    process.expect_absent("Show line numbers");
    process.expect(">Menu<");
    process.send(b"\r");
    process.send(&b"\x1b[B".repeat(6));
    process.send(b"\x1b[C\r");
    process.expect("Show line numbers");
    process.send(b"\x1b");
    process.expect_absent("Show line numbers");
    process.expect(">Menu<");
    process.send(b"\x1b[15~");
    process.expect("Show line numbers");
    process.send(b"\x1b");
    process.expect_absent("Show line numbers");
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// Clipboard fields share draft validation and survive an editor restart.
#[test]
fn clipboard_settings_validate_save_and_reload() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("ede/config.toml");
    let start = || {
        PtyChild::editor_with_options(
            Some("xterm-256color"),
            std::iter::empty::<&str>(),
            None,
            Some(root.path()),
            None,
        )
    };
    let mut process = start();
    process.expect("New Scratch");
    process.resize(40, 8);
    process.send(b"\x1b[15~");
    process.click_label("[Clip]", 1);
    process.expect("Remote copy limit [10  ] [MB ▾]");
    process.expect("tmux clipboard timeout [2   ] [s ▾]");
    process.click_label("[MB ▾]", 1);
    process.expect("[KB]");
    process.expect("[MB]");
    process.expect("[GB]");
    process.send(b"\x1b[B\x1b");
    process.expect_absent("[GB]");
    process.expect("Remote copy limit [10  ] [MB ▾]");
    process.click_label("[s ▾]", 1);
    process.expect("[ms]");
    process.expect("[s]");
    process.send(b"\x1b");
    process.expect_absent("[ms]");
    process.resize(80, 24);
    // Both layouts show the field. Wait for the wide sidebar before locating it.
    process.expect("[Clipboard]");
    process.click_label("Remote copy limit", 1);
    process.send(b"\x7f\x7f-1\r");
    process.click_label("[MB ▾]", 1);
    process.expect_absent("[GB]");
    process.expect("Enter a whole number");
    process.click_label("[Save]", 1);
    process.expect("Enter a whole number");
    assert!(!config.exists());
    process.send(b"\x7f\x7f32\r");
    process.expect("Remote copy limit [32  ] [MB ▾]");
    process.click_label("[MB ▾]", 1);
    process.click_label("Remote copy limit", 1);
    process.expect_absent("[GB]");
    process.expect("Remote copy limit [32  ] [MB ▾]");
    process.send(b"\r");
    let (row, column) = process.label_position("[GB]");
    let (outside_row, outside_column) = process.label_position("Remote copy limit");
    process.send(
        format!("\x1b[<0;{column};{row}M\x1b[<0;{outside_column};{outside_row}m\r").as_bytes(),
    );
    process.expect_absent("[GB]");
    process.expect("Remote copy limit [32  ] [MB ▾]");
    process.send(b"\r");
    process.click_label("[GB]", 1);
    process.expect("Remote copy limit [32  ] [GB ▾]");
    process.click_label("tmux clipboard timeout", 1);
    process.send(b"\x7f500\t\r");
    process.expect("[ms]");
    process.expect("[s]");
    process.send(b"\x1b[A\r");
    process.expect("tmux clipboard timeout [500 ] [ms ▾]");
    process.click_label("Copy to all tmux clients", 1);
    process.expect("Copy to all tmux clients · On");
    process.click_label("[Save]", 1);
    process.expect_status("Settings saved");
    let saved = std::fs::read_to_string(&config).unwrap();
    let clipboard = toml::from_str::<toml::Table>(&saved).unwrap();
    let clipboard = &clipboard["clipboard"];
    assert_eq!(clipboard["remote_copy_limit"].as_integer(), Some(32));
    assert_eq!(clipboard["remote_copy_unit"].as_str(), Some("GB"));
    assert_eq!(clipboard["tmux_timeout"].as_integer(), Some(500));
    assert_eq!(clipboard["tmux_timeout_unit"].as_str(), Some("ms"));
    assert_eq!(clipboard["tmux_copy_all"].as_bool(), Some(true));
    process.click_label("Copy to all tmux clients", 1);
    process.expect("Copy to all tmux clients · Off");
    process.click_label("[Discard]", 1);
    process.expect("Discard unsaved");
    process.click_label("[Discard]", 1);
    process.expect("Copy to all tmux clients · On");
    assert_eq!(std::fs::read_to_string(&config).unwrap(), saved);
    process.click_label("[Exit]", 1);
    process.expect_absent("Remote copy limit");
    process.send(b"\x11");
    assert!(process.wait().success());

    let mut process = start();
    process.expect_status("User config");
    process.send(b"\x1b[15~");
    process.click_label("Clipboard", 1);
    process.expect("Remote copy limit [32  ] [GB ▾]");
    process.expect("tmux clipboard timeout [500 ] [ms ▾]");
    process.expect("Copy to all tmux clients · On");
}

/// Remote's pages are reached from the sidebar by keyboard, the SSL rows
/// edit and save `[remote.http.ssl]`, and a 40×8 pane shows the page
/// selector instead of sidebar rows.
#[test]
fn settings_ssl_skip_list_saves_from_the_remote_pages() {
    let root = tempfile::tempdir().unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        None,
        Some(root.path()),
        None,
    );
    process.resize(80, 24);
    process.expect("New Scratch");
    process.send(b"\x1b[15~");
    process.expect("Show line numbers");
    process.click_label("[Remote]", 1);
    process.expect("Remote › Protocols");
    process.expect("HTTPS · On");
    // Down walks the pages under Remote; Right enters the HTTP page's rows.
    process.send(b"\x1b[B\x1b[B");
    process.expect("Remote › HTTP");
    process.send(b"\x1b[C");
    process.expect(">Open HTTP(S) addresses · Off");
    process.send(&b"\x1b[B".repeat(8));
    process.expect(">Skip SSL Verification · Off");
    process.send(b"\r");
    process.expect("Skip SSL Verification · On");
    process.expect("an empty list skips nothing");
    process.send(b"\x1b[B\r");
    process.expect("Remote › HTTP › Only for these domains");
    process.expect("Each domain also skips its subdomains");
    process.send(b"\r");
    process.send(b"*.Lab.Test\r");
    process.expect("[ - ] lab.test");
    process.send(b"\x1b");
    process.expect(">Only for these domains (1) ›");
    process.click_label("[Save]", 1);
    process.expect_status("Settings saved");
    let config = std::fs::read_to_string(root.path().join("ede/config.toml")).unwrap();
    assert!(
        config.contains("[remote.http.ssl]\nskip_verification = true\ndomains = [\"lab.test\"]"),
        "{config}"
    );
    assert!(!config.contains("allowed_domains"), "{config}");

    process.resize(40, 8);
    process.expect("[HTTP");
    process.expect("Only for these domains (1)");
}

/// A target for SSH that is added in Settings is listed after a restart, and
/// where the computer has an `ssh`, that says which values it would use.
#[test]
fn settings_ssh_target_is_there_after_a_restart() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("ede/config.toml");
    let open = || {
        let mut process = PtyChild::editor_with_options(
            Some("xterm-256color"),
            std::iter::empty::<&str>(),
            None,
            Some(root.path()),
            None,
        );
        process.resize(100, 30);
        process.expect("New Scratch");
        process.send(b"\x1b[15~");
        process.expect("Show line numbers");
        process.click_label("[SSH]", 1);
        process.expect("SSH › Targets");
        process
    };
    let mut process = open();
    process.click_label("[ + ]", 1);
    process.expect("[Add] [Cancel]");
    process.send(b"buildbox\r");
    process.expect("SSH › Targets › buildbox");
    process.expect(">Host                      (not set)");
    process.send(b"\rbuildbox.lan\r");
    process.expect(">Host                      buildbox.lan");
    process.send(b"\x1b[B\r2222\r");
    process.expect(">Port                      2222");
    process.send(b"\x1b[B\x1b[B\r~/.ssh/id_ed25519\r");
    process.expect(">Key file                  ~/.ssh/id_ed25519");
    assert!(!config.exists());
    process.click_label("[Save]", 1);
    process.expect_status("Settings saved");
    let quit = |mut process: PtyChild| {
        process.click_label("[Exit]", 1);
        process.expect_absent("Settings ·");
        process.send(b"\x11");
        assert!(process.wait().success());
    };
    quit(process);
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        "[[ssh.targets]]\nname = \"buildbox\"\nhost = \"buildbox.lan\"\nport = 2222\n\n\
         [ssh.targets.options]\nIdentityFile = \"~/.ssh/id_ed25519\"\n"
    );

    let mut restarted = open();
    restarted.click_label_until("buildbox.lan:2222", "SSH › Targets › buildbox");
    restarted.expect(" Key file                  ~/.ssh/id_ed25519");
    if Command::new("ssh").arg("-V").output().is_ok() {
        restarted.click_label_until("Values in effect ›", "What ssh will use for buildbox");
        restarted.expect(" Port                      2222");
        restarted.expect("All values (");
    }
    quit(restarted);
}

/// Save commits a still-focused scalar, and a failed scalar edit survives a resize.
#[test]
fn settings_footer_saves_pending_value() {
    let root = tempfile::tempdir().unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        None,
        Some(root.path()),
        None,
    );
    process.resize(40, 8);
    process.expect("New Scratch");
    process.send(b"\x1b[15~");
    process.expect("Show line numbers");
    show_recovery(&mut process, "[Rec]");
    process.send(b"\r\x7f7");
    process.click_label("[Save]", 1);
    process.expect_status("Settings saved");
    let config = std::fs::read_to_string(root.path().join("ede/config.toml")).unwrap();
    assert!(
        config.contains("checkpoint_interval_seconds = 7"),
        "{config}"
    );
    process.send(b"\r\x7fx");
    process.click_label("[Save]", 1);
    process.expect("Enter a whole number from 1 to 3600");
    process.click_label("[Exit]", 1);
    process.expect(">Keep Editing<");
    process.click_label("Save and Exit", 1);
    process.expect("Checkpoint interval (s) x");
    process.expect("Enter a whole number from 1 to 3600");
    process.resize(20, 4);
    process.expect("Resize to 40x8");
    process.resize(40, 8);
    process.expect("Checkpoint interval (s) x");
    assert_eq!(
        std::fs::read_to_string(root.path().join("ede/config.toml")).unwrap(),
        config
    );
    process.send(b"\x1b");
    process.expect("Checkpoint interval (s) 7");
    process.send(b"\x1b");
    process.expect_absent("Checkpoint interval");
    process.click_label("[Quit]", 1);
    assert!(process.wait().success());
}

/// The first close control targets the inactive tab and leaves the active view in place.
#[test]
fn tab_strip_closes_inactive_tab_by_id() {
    let has_tab_divider = |process: &PtyChild| {
        process
            .parser
            .screen()
            .rows(0, ALL_COLUMNS)
            .next()
            .unwrap()
            // Every heading ends in `×│` (the last one's divider may be the
            // header divider's), so two of them mean a divider between tabs.
            .matches("×│")
            .count()
            >= 2
    };
    let root = tempfile::tempdir().unwrap();
    let one = root.path().join("one.txt");
    let two = root.path().join("two.txt");
    std::fs::write(&one, "first document").unwrap();
    std::fs::write(&two, "second document").unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [&one, &two],
        None,
        Some(root.path()),
        None,
    );
    process.expect("one.txt ×");
    process.expect_body("first document", support::timeout());
    process.expect_status("Ready");
    assert!(has_tab_divider(&process));
    process.expect_absent("Use defaults for this session");
    process.send(b"edited ");
    process.expect_body("edited first document", support::timeout());
    process.click_label("two.txt", 1);
    process.expect_body("second document", support::timeout());
    process.send(b"\x1b[C\x1b[C");
    process.expect_status("Col 3");
    let strip = process.parser.screen().rows(0, ALL_COLUMNS).next().unwrap();
    let first_close = strip.find('×').unwrap();
    let column = unicode_width::UnicodeWidthStr::width(&strip[..first_close]) + 1;
    process.send(b"\x1bOQ");
    process.expect("Actions (wheel/arrows)");
    // The first row is blank beside the menu. The first click closes the menu,
    // and the second one does not close the tab that is back by then.
    let click = format!("\x1b[<0;{column};1M\x1b[<0;{column};1m");
    process.send(click.repeat(2).as_bytes());
    process.expect_absent("Actions (wheel/arrows)");
    process.expect("one.txt");
    process.expect_status("Col 3");
    process.barrier();
    process.expect_absent("Close —");
    process.click_label_until("×", "Close —");
    process.expect("one.txt");
    process.send(b"\r");
    process.expect_absent("Save your changes before continuing?");
    process.expect_body("second document", support::timeout());
    process.expect_status("Col 3");
    assert_eq!(std::fs::read(&one).unwrap(), b"first document");
    process.click_label("×", 1);
    process.expect("Close —");
    process.send(b"\t\r");
    // The outcome stays on the status row after the tab is gone.
    process.expect_status("one.txt — Saved");
    process.expect_absent("×│two.txt");
    assert!(!has_tab_divider(&process));
    process.expect_status("one.txt — Saved");
    process.expect_body("second document", support::timeout());
    process.expect_status("Col 3");
    assert_eq!(std::fs::read(&one).unwrap(), b"edited first document");
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// Inactive scratch Save As names the parked tab and leaves the active view at its old caret.
#[test]
fn inactive_scratch_close_names_save_as_target() {
    let root = tempfile::tempdir().unwrap();
    let other = root.path().join("other.txt");
    let destination = root.path().join("saved.txt");
    std::fs::write(&other, "active body").unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [&other],
        None,
        Some(root.path()),
        None,
    );
    process.expect_status("Ready");
    process.send(b"\x0e");
    process.expect_active_tab("~Untitled 1");
    process.send(b"parked content");
    process.expect_body("parked content", support::timeout());
    process.send(b"\x1b[18~");
    process.expect_body("active body", support::timeout());
    process.send(b"\x1b[C");
    process.expect_status("Col 2");
    // The first × belongs to the active file. The second belongs to the parked scratch.
    let strip = process.parser.screen().rows(0, ALL_COLUMNS).next().unwrap();
    let offset = strip.match_indices('×').nth(1).unwrap().0;
    let column = unicode_width::UnicodeWidthStr::width(&strip[..offset]) + 1;
    process.send(format!("\x1b[<0;{column};1M\x1b[<0;{column};1m").as_bytes());
    process.expect("Close — Untitled 1");
    process.send(b"\t\r");
    process.expect("Save As (new path)");
    process.resize(40, 8);
    process.expect("Save Untitled 1");
    process.send(destination.as_os_str().as_encoded_bytes());
    process.send(b"\r");
    process.expect_absent("Save As (new path)");
    process.expect_body("active body", support::timeout());
    process.expect_active_tab("other");
    process.expect_absent("Untitled");
    process.expect_status("saved.txt — Saved");
    process.expect_status("Col 2");
    assert_eq!(std::fs::read(destination).unwrap(), b"parked content");
    assert_eq!(std::fs::read(other).unwrap(), b"active body");
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// Markdown reaches the real terminal as colored, editable source and honors Plain Text.
#[test]
fn markdown_source_renders_syntax_colors() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.md");
    std::fs::write(
        &path,
        concat!(
            "# Heading\n## Second\n### Third\n#### Fourth\n##### Fifth\n###### Sixth\n\n",
            "Setext One\n==========\n\nSetext Two\n----------\n\n",
            "- Dash\n+ Plus\n* Star\n\n1. Dot\n\n1) Paren\n\nOrdinary prose\n",
        ),
    )
    .unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.resize(80, 26);
    process.expect("# Heading");
    for (index, color) in [13, 14, 12, 10, 11, 9].into_iter().enumerate() {
        syntax_color(&mut process, index as u16 + 2, 0, vt100::Color::Idx(color));
        syntax_color(
            &mut process,
            index as u16 + 2,
            index as u16 + 2,
            vt100::Color::Idx(color),
        );
    }
    for (row, color) in [(8, 13), (9, 13), (11, 14), (12, 14)] {
        syntax_color(&mut process, row + 1, 0, vt100::Color::Idx(color));
    }
    for (row, marker_len, color) in [
        (14, 1, 11),
        (15, 1, 11),
        (16, 1, 11),
        (18, 2, 14),
        (20, 2, 14),
    ] {
        for column in 0..marker_len {
            syntax_color(&mut process, row + 1, column, vt100::Color::Idx(color));
        }
        syntax_color(&mut process, row + 1, marker_len + 1, vt100::Color::Default);
    }
    process.expect("Ordinary prose");
    syntax_color(&mut process, 23, 0, vt100::Color::Default);
    run_action(&mut process, "Highlighting", 0);
    process.expect("Auto (Markdown)");
    process.send(b"\x1b[B\r");
    process.expect_absent("Auto (Markdown)");
    process.expect("# Heading");
    syntax_color(&mut process, 2, 2, vt100::Color::Default);
    syntax_color(&mut process, 15, 0, vt100::Color::Default);
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A mixed Markdown page keeps structural marks, code, and inline meaning distinguishable.
#[test]
fn markdown_mixed_source_uses_distinct_styles() {
    use vt100::Color::{Default, Idx};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("guide.md");
    let lines = [
        "# Reference",
        "1. Ordered step",
        "   - Child bullet",
        "     1) Grandchild number",
        "2. Next step",
        "",
        "- Parent bullet",
        "  1. Child number",
        "     + Grandchild bullet",
        "- [ ] Pending",
        "- [x] Done",
        "",
        "> Plain quote with *light*, **strong**, ~~old~~, and `code`.",
        "> Continuation with `` `literal` `` and \\* escape.",
        "> > Nested quote.",
        ">",
        "> ```rust",
        "> let answer = 42;",
        "> ```",
        "",
        "~~~unknown",
        "# literal > inside fence",
        "~~~",
        "",
        "    - indented literal",
        "",
        "Name | Count",
        ":--- | ---:",
        "`x` | **two**",
        "",
        "[Visible](https://example.test \"title\") and ![Picture](p.png)",
        "[Shortcut] and [Full][Shortcut] and [Shortcut][]",
        "",
        "[Shortcut]: https://example.test/reference \"Ref title\"",
        "",
        "See <https://example.test> <a@example.test> &amp; &#42; and <kbd>Enter</kbd>.",
        "",
        "Break\\",
        "next line",
        "",
        "***",
        "",
        "<div class=\"example\">",
        "<!-- HTML note -->",
        "</div>",
    ];
    std::fs::write(&path, lines.join("\n") + "\n").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect("# Reference");
    process.resize(100, 48);
    process.expect("HTML note");
    for (sample, offset, color) in [
        ("1. Ordered", 0, Idx(14)),
        ("- Child bullet", 0, Idx(11)),
        ("1) Grandchild", 1, Idx(14)),
        ("2. Next", 0, Idx(14)),
        ("- Parent bullet", 0, Idx(11)),
        ("1. Child number", 1, Idx(14)),
        ("+ Grandchild", 0, Idx(11)),
        ("[ ] Pending", 1, Idx(11)),
        ("[x] Done", 1, Idx(10)),
        ("Child bullet", 0, Default),
        ("> Plain quote", 0, Idx(12)),
        ("Plain quote", 0, Default),
        ("> Continuation", 0, Idx(12)),
        ("> > Nested", 2, Idx(12)),
        ("*light*", 1, Idx(13)),
        ("**strong**", 2, Idx(11)),
        ("~~old~~", 2, Idx(8)),
        ("`code`", 0, Idx(12)),
        ("`code`", 1, Idx(10)),
        ("`` `literal` ``", 1, Idx(12)),
        ("`` `literal` ``", 3, Idx(10)),
        ("\\* escape", 0, Idx(10)),
        ("```rust", 0, Idx(12)),
        ("```rust", 3, Idx(11)),
        ("let answer", 0, Idx(14)),
        ("answer = 42", 9, Idx(13)),
        ("~~~unknown", 0, Idx(12)),
        ("# literal >", 0, Idx(10)),
        ("- indented literal", 0, Idx(10)),
        ("Name | Count", 0, Idx(13)),
        ("Name | Count", 5, Idx(8)),
        (":--- | ---:", 0, Idx(8)),
        ("`x` | **two**", 4, Idx(8)),
        ("**two**", 2, Idx(11)),
        ("[Visible]", 0, Idx(8)),
        ("[Visible]", 1, Idx(14)),
        ("(https://", 1, Idx(12)),
        ("![Picture]", 2, Idx(14)),
        ("[Full][Shortcut]", 1, Idx(14)),
        ("[Shortcut][]", 1, Idx(14)),
        ("https://example.test/reference", 0, Idx(12)),
        ("<https://", 1, Idx(12)),
        ("<a@example.test>", 1, Idx(12)),
        ("&amp;", 0, Idx(13)),
        ("&#42;", 0, Idx(13)),
        ("<kbd>", 1, Idx(14)),
        ("Enter", 0, Default),
        ("Break\\", 5, Idx(10)),
        ("***", 0, Idx(8)),
        ("<div class", 1, Idx(14)),
        ("class=", 0, Idx(11)),
        ("<!-- HTML note", 0, Idx(8)),
    ] {
        let (row, column) = lines
            .iter()
            .enumerate()
            .find_map(|(row, line)| line.find(sample).map(|column| (row, column)))
            .unwrap();
        syntax_color(
            &mut process,
            row as u16 + 2,
            (column + offset) as u16,
            color,
        );
    }
    syntax_color(&mut process, 20, 2, Idx(12)); // Closing fence in the quote.
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// H03: language detection follows the opened name and changes only on a committed Save As.
#[test]
fn tab_details_language_follows_opened_name_and_committed_save_as() {
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("actual.txt");
    let opened = directory.path().join("source.RS");
    let busy = directory.path().join("existing.py");
    let saved = directory.path().join("copy.TS");
    std::fs::write(&target, b"source text\n").unwrap();
    std::fs::write(&busy, b"existing\n").unwrap();
    std::os::unix::fs::symlink(&target, &opened).unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&opened));
    process.expect_status("Ready");

    let show_language = |expected, process: &mut PtyChild| {
        run_action(process, "Tabs", 2);
        process.expect(expected);
        process.send(b"\x1b");
        process.expect_absent(expected);
    };
    show_language("Language: Rust (Auto)", &mut process);

    process.send(b"\x1bOS");
    process.expect("Save As (new path)");
    process.send(busy.as_os_str().as_encoded_bytes());
    process.send(b"\r");
    process.expect("Destination exists");
    process.send(b"\x1b");
    process.expect_absent("Save As (new path)");
    show_language("Language: Rust (Auto)", &mut process);

    process.send(b"\x1bOS");
    process.expect("Save As (new path)");
    process.send(saved.as_os_str().as_encoded_bytes());
    process.send(b"\r");
    process.expect_status("Saved");
    show_language("Language: TypeScript (Auto)", &mut process);

    run_action(&mut process, "Highlighting", 0);
    process.expect("Auto (TypeScript)");
    process.send(&[b"\x1b[B".repeat(11).as_slice(), b"\r"].concat());
    show_language("Language: JSON (Manual)", &mut process);
    process.send(b"\x0e");
    process.expect("Untitled 1");
    show_language("Language: Plain Text (Auto)", &mut process);
    process.send(b"\x17");
    process.expect("Unsaved changes");
    process.send(b"\t\t\r");
    process.expect_active_tab("copy.TS");
    process.expect_absent("Untitled 1");
    show_language("Language: JSON (Manual)", &mut process);

    assert_eq!(std::fs::read(&saved).unwrap(), b"source text\n");
    assert_eq!(std::fs::read(&busy).unwrap(), b"existing\n");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// The status row follows the active caret while Details reads the selected tab.
#[test]
fn status_bar_tracks_cursor_and_inactive_tab_details() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("one.txt");
    let second = directory.path().join("two.txt");
    std::fs::write(&path, "one\n\tabc\n").unwrap();
    std::fs::write(&second, "second document").unwrap();
    let mut process =
        PtyChild::editor_with_options(Some("xterm-256color"), [&path, &second], None, None, None);

    let check_footer = |process: &mut PtyChild, width, position: &str| {
        let suffix = format!("│ {position}");
        process.expect_status(&suffix);
        let screen = process.parser.screen();
        assert!(screen.rows(0, width).last().unwrap().contains(&suffix));
        // The terminal's own colors, so the footer reads on light themes.
        for x in 0..width {
            let cell = screen.cell(23, x).unwrap();
            assert_eq!(cell.fgcolor(), vt100::Color::Default, "column {x}");
            assert_eq!(cell.bgcolor(), vt100::Color::Default, "column {x}");
        }
    };

    process.expect_status("Ready");
    check_footer(&mut process, 80, "Ln 1, Col 1");
    process.send(b"\x1b[B\x1b[C");
    check_footer(&mut process, 80, "Ln 2, Col 5");
    process.resize(40, 24);
    process.send(b"\x1b[C");
    check_footer(&mut process, 40, "Ln 2, Col 6");
    run_action(&mut process, "Tabs", 2);
    process.expect("Tab Details");
    process.expect_body("Ln 2, Col 6", support::timeout());
    process.send(b"\x1b");
    process.expect_absent("Tab Details");

    process.send(b"\x1b[19~");
    process.expect_body("second document", support::timeout());
    check_footer(&mut process, 40, "Ln 1, Col 1");
    process.click_label("[Tabs]", 1);
    process.send(b"\x1b[A");
    process.click_label("[Details]", 1);
    process.expect_body("Ln 2, Col 6", support::timeout());
    check_footer(&mut process, 40, "Ln 1, Col 1");
    std::fs::write(&path, "one\nz\n").unwrap();
    process.expect_body("Ln 2, Col 2", support::timeout());
    process.send(b"\x1b");
    process.expect(">Details<");
    // `>Details<` is still drawn beside Tab Details; wait for it to close.
    process.expect_absent("Tab Details");
    process.click_label(" one.txt", 2);
    process.expect_absent("┌ Tabs ");
    check_footer(&mut process, 40, "Ln 2, Col 2");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Both dividers reserve their rows and preserve the editor's caret and selection.
#[test]
fn workspace_dividers_reserve_their_rows() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("divider.txt");
    std::fs::write(&file, "one\ntwo\nthree\nfour\nfive\nsix\nlast document row").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&file));

    let check_dividers = |process: &PtyChild, width: u16, height: u16| {
        let screen = process.parser.screen();
        for row in [1, height - 2] {
            assert_eq!(
                screen.rows(0, width).nth(usize::from(row)).unwrap(),
                "─".repeat(usize::from(width))
            );
            for x in 0..width {
                let cell = screen.cell(row, x).unwrap();
                assert_eq!(cell.fgcolor(), vt100::Color::Default);
                assert_eq!(cell.bgcolor(), vt100::Color::Default);
            }
        }
    };

    process.expect_status("Ln 1, Col 1");
    check_dividers(&process, 80, 24);
    process.resize(40, 8);
    process.expect_status("│ Ln 1, Col 1 │ LF │ Plain Text");
    process.expect_visible_cursor((2, DOCUMENT_GUTTER));
    mouse_clicks(&mut process, 2 + DOCUMENT_GUTTER as usize, 3, 0, 1);
    process.expect_status("Ln 1, Col 2");
    process.send(b"\x1b[1;5F");
    process.expect_status("Ln 7, Col 18");
    process.expect_body("last document row", support::timeout());
    process.expect_visible_cursor((5, 17 + DOCUMENT_GUTTER));
    check_dividers(&process, 40, 8);

    process.send(b"\x1b[1;2D"); // Select the last character.
    process.expect_status("Ln 7, Col 17");
    mouse_clicks(&mut process, 1, 2, 0, 1);
    mouse_clicks(&mut process, 1, 7, 0, 1);
    process.send(b"x\x13");
    process.expect_status("Saved");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "one\ntwo\nthree\nfour\nfive\nsix\nlast document rox"
    );
    check_dividers(&process, 40, 8);
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// An editor drag autoscrolls at each divider and selects text through the last visible row.
#[test]
fn workspace_drag_autoscrolls_past_both_dividers() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("drag.txt");
    let contents: String = (1..=15).map(|n| format!("line {n:02}\n")).collect();
    std::fs::write(&file, &contents).unwrap();
    let mut process = mouse_copy_editor(&root, &[&file]);
    process.expect_status("Ln 1, Col 1");
    process.resize(40, 8);
    process.expect_status("│ Ln 1, Col 1 │ LF");
    process.click_label("line 04", 1);
    process.expect_status("Ln 4, Col 1");
    process.send(b"\x1b[<0;1;6M\x1b[<32;4;7M");
    process.expect_body("line 05", support::timeout());
    process.reset_output();
    process.send(b"\x1b[<0;4;7m\x03");
    process.expect_raw("\x1b]52;c;");

    process.send(b"\x1b[1;5F");
    process.expect_body("line 13", support::timeout());
    process.send(b"\x1b[<0;1;3M\x1b[<32;4;2M");
    process.expect_body("line 12", support::timeout());
    process.reset_output();
    process.send(b"\x1b[<0;4;2m\x03");
    process.expect_raw("\x1b]52;c;");
    process.send(b"\x11");
    assert!(process.wait().success());
    assert_eq!(std::fs::read_to_string(file).unwrap(), contents);
}

/// Both views use live buffer metadata, including the selected parked tab.
#[test]
fn document_information_tracks_edits_and_parked_tabs() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("mixed.notes");
    let empty = directory.path().join("empty.txt");
    let config = directory.path().join("ede");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("highlighting.toml"),
        "[files.extensions]\nnotes = 'rust'\n",
    )
    .unwrap();
    std::fs::write(&file, format!("é\r\nnext\n{}", "a".repeat(1014))).unwrap();
    std::fs::write(&empty, "").unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [&file, &empty],
        None,
        Some(directory.path()),
        None,
    );

    process.expect_status("Ln 1, Col 1 │ 3 lines · 1,023 B │ CRLF │ Rust");
    process.send(b"x");
    process.expect_status("Ln 1, Col 2 │ 3 lines · 1.0 KiB │ CRLF │ Rust");
    process.send(b"\r");
    process.expect_status("Ln 2, Col 1 │ 4 lines · 1.0 KiB │ CRLF │ Rust");
    run_action(&mut process, "Tabs", 2);
    process.expect_body("4 lines · 1.0 KiB", support::timeout());
    process.expect_body("Line ending: CRLF", support::timeout());
    process.send(b"\x1b");
    process.expect_absent("Tab Details");
    process.send(b"\x13");
    process.expect_status("Saved");
    assert!(
        std::fs::read(&file)
            .unwrap()
            .starts_with("x\r\né\r\n".as_bytes())
    );
    process.send(b"\x1a");
    process.expect_status("3 lines · 1.0 KiB │ CRLF │ Rust");
    process.send(b"\x1a");
    process.expect_status("3 lines · 1,023 B │ CRLF │ Rust");
    run_action(&mut process, "Tabs", 2);
    process.expect_body("3 lines · 1,023 B", support::timeout());
    process.expect_body("Line ending: CRLF", support::timeout());
    process.expect_body("Language: Rust (Auto)", support::timeout());
    process.send(b"\x1b");
    process.expect_absent("Tab Details");

    process.send(b"\x13");
    process.expect_status("Saved");
    process.send(b"\x1b[19~");
    process.expect_status("Ln 1, Col 1 │ 1 line · 0 B │ LF │ Plain Text");
    process.send("é".as_bytes());
    process.expect_status("Ln 1, Col 2 │ 1 line · 2 B │ LF │ Plain Text");
    process.send(b"\r");
    process.expect_status("Ln 2, Col 1 │ 2 lines · 3 B │ LF │ Plain Text");
    process.send(b"\x1a");
    process.expect_status("Ln 1, Col 2 │ 1 line · 2 B │ LF │ Plain Text");
    process.send(b"\x1a");
    process.expect_status("Ln 1, Col 1 │ 1 line · 0 B │ LF │ Plain Text");
    process.click_label("[Tabs]", 1);
    process.send(b"\x1b[A");
    process.click_label("[Details]", 1);
    process.expect_body("Ln 1, Col 1", support::timeout());
    process.expect_body("3 lines · 1,023 B", support::timeout());
    process.expect_body("Line ending: CRLF", support::timeout());
    process.expect_body("Language: Rust (Auto)", support::timeout());
    process.expect_status("1 line · 0 B │ LF │ Plain Text");

    // Half of the old frame, cut to the new size, can show every field.
    let start = process.output.len();
    process.resize(40, 8);
    process.expect_redraw_since(start);
    let mut visible = [false; 4];
    for offset in 0..20 {
        process.drain();
        let contents = process.parser.screen().contents();
        for (found, field) in visible.iter_mut().zip([
            "Ln 1, Col 1",
            "3 lines · 1,023 B",
            "Line ending: CRLF",
            "Language: Rust (Auto)",
        ]) {
            *found |= contents.lines().take(7).any(|row| row.contains(field));
        }
        if visible.iter().all(|found| *found) {
            break;
        }
        process.send(b"\x1b[B");
        thread::sleep(Duration::from_millis(25));
        assert!(offset < 19, "unreachable fields: {visible:?}");
    }
    process.send(b"\x1b");
    process.expect_absent("Tab Details");
    process.send(b"\x1b");
    process.expect_absent("┌ Tabs ");
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// Details tracks the first line ending of a parked file across external refreshes.
#[test]
fn tab_details_tracks_parked_file_line_ending() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("mixed.txt");
    std::fs::write(&path, b"one\rtwo\r\nthree\nfour\n").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect_status("Ready");
    process.send(b"\x0e");
    process.expect("Untitled 1");
    process.expect_status("Ready");
    process.send(b"active scratch");
    process.expect_body("active scratch", support::timeout());
    run_action(&mut process, "Tabs", 2);
    process.expect("Line ending: LF");
    process.send(b"\x1b");
    process.expect_absent("Tab Details");

    process.click_label("[Tabs]", 1);
    process.send(b"\x1b[A");
    process.click_label("[Details]", 1);
    process.expect("Line ending: CRLF");
    std::fs::write(&path, b"one\ntwo\r\nthree\r\n").unwrap();
    process.expect("Line ending: LF");
    process.send(b"\x1b");
    process.expect(">Details<");
    // `>Details<` is still drawn beside Tab Details; wait for it to close.
    process.expect_absent("Tab Details");
    process.send(b"\x1b");
    process.expect_absent("┌ Tabs ");
    process.expect_body("active scratch", support::timeout());
    process.send(b"\x01\x7f\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Stage 06 must expose a real non-modal search surface through portable input.
#[test]
fn literal_find_panel_uses_unsaved_text() {
    let mut terminal = PtyChild::editor();
    terminal.expect("Ready");
    terminal.send(b"one two one");
    terminal.expect("one two one");
    terminal.send(b"\x06");
    terminal.expect("Find:");
    terminal.send(b"one\r");
    terminal.expect("2 matches");
    terminal.send(b"\x1b");
    terminal.expect_absent("Find:");
    terminal.send(b"\x11");
    terminal.wait();
}

/// Portable Replace dispatch, confirmation, one atomic batch and ordinary Undo.
#[test]
fn literal_replace_all_confirmation_and_undo() {
    let mut terminal = PtyChild::editor();
    terminal.expect("Ready");
    terminal.send(b"one two one");
    terminal.expect("one two one");
    terminal.send(b"\x08");
    terminal.expect("Replace:");
    terminal.send(b"one\t1");
    terminal.click_label("[Replace All]", 1);
    terminal.expect("Replace all — confirm scope");
    terminal.expect(">Cancel<");
    terminal.send(b"\x1b");
    terminal.expect_absent("confirm scope");
    terminal.expect_body("one two one", support::timeout());
    terminal.send(b"\r");
    terminal.expect("Replace all — confirm scope");
    terminal.send(b"\x1b[D\r");
    terminal.expect("2 occurrences processed");
    terminal.expect("Replaced ·");
    terminal.send(b"\x1b");
    terminal.expect_absent("Options");
    terminal.expect("1 two 1");
    terminal.send(b"\x1a");
    terminal.expect("one two one");
    terminal.send(b"\x11");
    assert!(terminal.wait().success());
    terminal.assert_restored();
}

/// Text that ede draws only while its initial settings load, when it drops
/// every key but Escape: the bypass button and, below 40×8, the start of the
/// "Escape uses defaults" notice.
const SETTINGS_STARTING: [&str; 2] = ["Use defaults for this session", "Escape use"];

/// Test terminal, retained slave attributes, process, and a bounded diagnostic transcript.
struct PtyChild {
    _state_root: Option<tempfile::TempDir>,
    /// The child's `TMPDIR`, unless the test set one: document working
    /// directories an editor that is killed cannot remove are removed with
    /// it, and a test can check what a normal exit left there.
    temporary: Option<tempfile::TempDir>,
    child: Child,
    master: File,
    slave: File,
    original: Termios,
    output: Vec<u8>,
    /// Output that the screen model has not taken in yet, and when it came.
    pending: Vec<u8>,
    received: Instant,
    parser: vt100::Parser,
    keep_alive: bool,
    restored: Option<Termios>,
    /// When a lone Escape was sent, if nothing has followed it.
    escaped: Option<Instant>,
}

impl PtyChild {
    /// Spawn with a controlling terminal. Unsafe operations run only between fork and exec.
    fn spawn(mut command: Command) -> Self {
        Self::spawn_with_input(&mut command, None)
    }

    /// Attach a separate producer descriptor while keeping the PTY as the controlling tty.
    fn spawn_with_input(command: &mut Command, input: Option<Stdio>) -> Self {
        Self::spawn_sized(command, input, 80, 24)
    }

    /// Spawn on a PTY of `width` columns and `height` rows; either may be
    /// zero, as a terminal reports before its window is laid out. The screen
    /// model keeps at least one row and column.
    fn spawn_sized(command: &mut Command, input: Option<Stdio>, width: u16, height: u16) -> Self {
        let state_root = if command
            .get_envs()
            .any(|(name, value)| name == "EDE_STATE_DIR" && value.is_some())
        {
            None
        } else {
            let directory = tempfile::tempdir().unwrap();
            command.env("EDE_STATE_DIR", directory.path().join("state"));
            Some(directory)
        };
        let temporary = if command.get_envs().any(|(name, _)| name == "TMPDIR") {
            None
        } else {
            let directory = tempfile::tempdir().unwrap();
            command.env("TMPDIR", directory.path());
            Some(directory)
        };
        let pty = openpty(
            Some(&Winsize {
                ws_row: height,
                ws_col: width,
                ws_xpixel: 0,
                ws_ypixel: 0,
            }),
            None,
        )
        .unwrap();
        // Who starts there does not hold the terminal's own end, or closing it would
        // be noticed by nobody.
        fcntl(&pty.master, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).unwrap();
        let slave = File::from(pty.slave);
        let mut original = termios::tcgetattr(&slave).unwrap();
        original.input_flags.insert(InputFlags::IXON);
        termios::tcsetattr(&slave, SetArg::TCSANOW, &original).unwrap();
        command
            .stdin(input.unwrap_or_else(|| Stdio::from(slave.try_clone().unwrap())))
            .stdout(Stdio::from(slave.try_clone().unwrap()))
            .stderr(Stdio::from(slave.try_clone().unwrap()))
            .env_remove("NO_COLOR")
            .env("TERM", "xterm-256color")
            .env("PS1", "EDE_TEST_PROMPT> ");
        // SAFETY: setsid and ioctl are async-signal-safe; fd 1 is the already-duplicated
        // slave PTY. This closure performs no allocation, locking, or Rust-owned mutation.
        unsafe {
            command.pre_exec(|| {
                setsid().map_err(io::Error::from)?;
                if libc::ioctl(1, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        fcntl(&pty.master, FcntlArg::F_SETFL(OFlag::O_NONBLOCK)).unwrap();
        Self {
            _state_root: state_root,
            temporary,
            child,
            master: File::from(pty.master),
            slave,
            original,
            output: Vec::new(),
            pending: Vec::new(),
            received: Instant::now(),
            parser: vt100::Parser::new(screen_extent(height), screen_extent(width), 0),
            keep_alive: false,
            restored: None,
            escaped: None,
        }
    }

    /// Keep the parent shell alive until attributes are captured; macOS revokes a PTY on hangup.
    fn editor() -> Self {
        let mut process = Self::editor_with_term(Some("xterm-256color"));
        process.new_scratch();
        process
    }

    /// Create the scratch needed by a fixture through the regular New command.
    fn new_scratch(&mut self) {
        self.expect_body("New Scratch", support::timeout());
        self.expect_ready();
        self.send(b"\x0e");
        self.expect_status("Ready");
    }

    /// Attach to an existing session through the same mouse picker a user sees.
    fn choose_session(&mut self, label: &str) {
        self.open_sessions();
        self.expect("┌ Sessions");
        self.expect("[Switch]");
        self.click_row(label);
        self.click_label("[Switch]", 1);
        self.expect_absent("┌ Sessions");
    }

    /// Click a pane row by its label, ignoring the header, which can show the
    /// same session name on its session button.
    #[track_caller]
    fn click_row(&mut self, label: &str) {
        self.expect(label);
        let (row, column) = self
            .parser
            .screen()
            .rows(0, ALL_COLUMNS)
            .enumerate()
            .skip(1)
            .find_map(|(row, text)| {
                text.find(label).map(|start| {
                    let column = unicode_width::UnicodeWidthStr::width(&text[..start]);
                    (row + 1, column + 1)
                })
            })
            .unwrap_or_else(|| panic!("no pane row for {label}"));
        self.send(format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m").as_bytes());
    }

    /// Read all currently available output without blocking.
    ///
    /// The screen model takes in whole frames only. A frame can arrive in
    /// pieces, on macOS of at most 1 KiB, and half of one mixes two states: a
    /// button that has moved is still at its old place, a list still has its old
    /// rows. Output without a frame, such as a shell's, is taken in once nothing
    /// has followed it for a while.
    fn drain(&mut self) {
        let mut bytes = [0; 8192];
        loop {
            match self.master.read(&mut bytes) {
                Ok(0) => break,
                Ok(count) => {
                    self.output.extend_from_slice(&bytes[..count]);
                    self.pending.extend_from_slice(&bytes[..count]);
                    self.received = Instant::now();
                    assert!(
                        self.output.len() < 1024 * 1024,
                        "runaway terminal output\n{}",
                        self.transcript()
                    );
                }
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock
                        || error.raw_os_error() == Some(libc::EIO) =>
                {
                    break;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => panic!("PTY read: {error}"),
            }
        }
        if self.received.elapsed() > Duration::from_millis(250) {
            self.take_in_all();
        } else if let Some(end) = end_of_frames(&self.pending) {
            self.parser.process(&self.pending[..end]);
            self.pending.drain(..end);
        }
    }

    /// Show the screen model everything that was read, whole frame or not.
    fn take_in_all(&mut self) {
        self.parser.process(&std::mem::take(&mut self.pending));
    }

    /// Wait for actual displayed text; cursor positioning can split words in the raw stream.
    #[track_caller]
    fn expect(&mut self, text: &str) {
        self.expect_with_timeout(text, support::timeout());
    }

    /// Wait for the named tab's confirmation, even if its name is already in the strip.
    #[track_caller]
    fn expect_quit_confirmation(&mut self, filename: &str) {
        let deadline = support::deadline();
        loop {
            self.drain();
            let screen = self.parser.screen().contents();
            if screen
                .lines()
                .any(|row| row.contains("Quit — ") && row.contains(filename))
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "missing Quit confirmation for {filename:?}: {screen}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }
    /// Wait until ede says that an entry is deleted. When the Tab on screen shows a
    /// file of it, that Tab soon says that its file is gone, in the place of `text`.
    #[track_caller]
    fn expect_deleted(&mut self, text: &str) {
        let deadline = support::deadline();
        loop {
            self.drain();
            let screen = self.parser.screen().contents();
            if screen.contains(text) || screen.contains("File refresh unavailable") {
                return;
            }
            assert!(Instant::now() < deadline, "missing {text:?}: {screen}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Larger fixture preparation and long-line seeks have separately measured deadlines.
    #[track_caller]
    fn expect_with_timeout(&mut self, text: &str, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            self.drain();
            if self.parser.screen().contents().contains(text) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "missing {text:?} on screen:\n{}\nraw output: {}",
                self.parser.screen().contents(),
                self.transcript()
            );
            thread::sleep(Duration::from_millis(5));
        }
    }
    /// Wait until an overlay is actually dismissed before sending a dependent key.
    #[track_caller]
    fn expect_absent(&mut self, text: &str) {
        let deadline = support::deadline();
        loop {
            self.drain();
            let screen = self.parser.screen().contents();
            if !screen.contains(text) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "still showing {text:?}: {screen}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Observe document rows rather than a matching filename, help label or status message.
    #[track_caller]
    fn expect_body(&mut self, text: &str, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        loop {
            self.drain();
            let height = self.parser.screen().size().0.get();
            if self
                .parser
                .screen()
                .rows(0, ALL_COLUMNS)
                .skip(2)
                .take(height.saturating_sub(4) as usize)
                .any(|row| row.contains(text))
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "missing document text {text:?}: {}",
                self.parser.screen().contents()
            );
            thread::sleep(Duration::from_millis(2));
        }
    }
    /// Wait until the first document row starts with `text`.
    ///
    /// Use this after a burst of scroll input: an intermediate frame can already
    /// show a target row while later wheel events are still being applied, and a
    /// click aimed at that frame is rejected as stale. Only the final viewport
    /// puts the expected row at the top.
    #[track_caller]
    fn expect_top_row(&mut self, text: &str) {
        let deadline = support::deadline();
        loop {
            self.drain();
            let top = self
                .parser
                .screen()
                .rows(0, ALL_COLUMNS)
                .nth(2)
                .unwrap_or_default();
            if top.starts_with(text) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "first document row is not {text:?}: {}",
                self.parser.screen().contents()
            );
            thread::sleep(Duration::from_millis(2));
        }
    }
    /// Wait for plain shell output or a synchronization marker produced after application exit.
    fn expect_raw(&mut self, text: &str) {
        let deadline = support::deadline();
        loop {
            self.drain();
            if self
                .output
                .windows(text.len())
                .any(|window| window == text.as_bytes())
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "missing raw {text:?}: {}",
                self.transcript()
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Assert feedback appears in the status row rather than matching the empty document label.
    #[track_caller]
    fn expect_status(&mut self, text: &str) {
        let deadline = support::deadline();
        loop {
            self.drain();
            let row = self.parser.screen().rows(0, ALL_COLUMNS).last().unwrap();
            // While settings are still starting, the row also holds the
            // "Use defaults" button and keys other than Escape are dropped:
            // the editor is not ready for the caller's next input yet.
            if row.contains(text) && !self.settings_starting() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "missing status {text:?}: {}\n{}",
                self.parser.screen().contents(),
                self.transcript()
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Wait until the editor takes keys: it has drawn its status row (or,
    /// below 40×8, its "Resize to 40x8" notice) and no longer shows a
    /// settings-starting marker. While settings are still loading, every key
    /// but Escape is dropped, so text on screen (a file's body, a button) is
    /// not enough before the first key.
    #[track_caller]
    fn expect_ready(&mut self) {
        let deadline = support::deadline();
        loop {
            self.drain();
            let screen = self.parser.screen();
            let (height, width) = screen.size();
            let drawn = if width.get() < 40 || height.get() < 8 {
                screen.contents().contains("Resize to 40x8")
            } else {
                !screen
                    .rows(0, ALL_COLUMNS)
                    .last()
                    .unwrap()
                    .trim()
                    .is_empty()
            };
            if drawn && !self.settings_starting() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the editor never became ready: {}",
                self.parser.screen().contents()
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Whether the PTY currently has at least one row and one column, so the
    /// editor can draw a frame.
    fn has_cells(&self) -> bool {
        let mut size = Winsize {
            ws_row: 0,
            ws_col: 0,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: master is a valid PTY fd and size points to a writable winsize value.
        let result =
            unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCGWINSZ as _, &mut size) };
        assert_eq!(result, 0, "TIOCGWINSZ: {}", io::Error::last_os_error());
        size.ws_row > 0 && size.ws_col > 0
    }

    /// Whether the last drawn frame shows that the initial settings load is
    /// still running: the "Use defaults for this session" button at 40×8 and
    /// up, or the "Escape uses defaults" notice below it (cut to its first
    /// ten cells, which a 10-column screen still shows). Nothing else ede
    /// draws contains either text.
    fn settings_starting(&self) -> bool {
        let contents = self.parser.screen().contents();
        SETTINGS_STARTING
            .iter()
            .any(|marker| contents.contains(marker))
    }

    /// Hold input while the visible frame shows the settings load still
    /// running, when ede drops every key but Escape and would silently lose
    /// the caller's bytes (or, for a lone Escape, skip the settings the test
    /// set up). A screen that shows no ede frame yet, such as a shell prompt
    /// before launch, is not held. Neither is a PTY with no rows or columns:
    /// ede draws nothing there, so the frame on screen is stale.
    #[track_caller]
    fn await_settings(&mut self) {
        let deadline = support::deadline();
        loop {
            self.drain();
            if !self.settings_starting() || !self.has_cells() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "settings never finished loading: {}",
                self.parser.screen().contents()
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Whether the status row, after reading pending output, holds `text`.
    fn status_contains(&mut self, text: &str) -> bool {
        self.drain();
        self.parser
            .screen()
            .rows(0, ALL_COLUMNS)
            .last()
            .unwrap()
            .contains(text)
    }

    /// A resize can draw the new chrome before its document view becomes ready.
    #[track_caller]
    fn expect_visible_cursor(&mut self, position: (u16, u16)) {
        let deadline = support::deadline();
        loop {
            self.drain();
            let screen = self.parser.screen();
            if !screen.hide_cursor() && screen.cursor_position() == position {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "expected a visible cursor at {position:?}, got {:?} (hidden: {})",
                screen.cursor_position(),
                screen.hide_cursor()
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// The cursor is hidden after the text of the frame is drawn.
    #[track_caller]
    fn expect_hidden_cursor(&mut self) {
        let deadline = support::deadline();
        while !self.parser.screen().hide_cursor() {
            assert!(Instant::now() < deadline, "the cursor stays visible");
            thread::sleep(Duration::from_millis(5));
            self.drain();
        }
    }

    /// Wait for the bracketed tab and its active terminal attributes.
    #[track_caller]
    fn expect_active_tab(&mut self, label: &str) {
        let deadline = support::deadline();
        loop {
            self.drain();
            let screen = self.parser.screen();
            let strip = screen.rows(0, ALL_COLUMNS).next().unwrap();
            if let Some(start) = strip.find(label)
                && screen
                    .cell(
                        0,
                        unicode_width::UnicodeWidthStr::width(&strip[..start]) as u16,
                    )
                    .is_some_and(|cell| cell.inverse())
            {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "active tab {label:?} missing: {}",
                screen.contents()
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// Separate subsequent assertions from text drawn by earlier frames.
    fn reset_output(&mut self) {
        self.drain();
        self.take_in_all();
        self.output.clear();
    }

    /// The one-based terminal coordinates of `label` on the screen as it
    /// is now, or `None` when no single row holds it.
    fn find_label(&self, label: &str) -> Option<(usize, usize)> {
        self.parser
            .screen()
            .rows(0, ALL_COLUMNS)
            .enumerate()
            .find_map(|(row, text)| {
                text.find(label).map(|start| {
                    let column = unicode_width::UnicodeWidthStr::width(&text[..start]);
                    (row + 1, column + 1)
                })
            })
    }

    /// Locate a visible label in one-based terminal coordinates.
    ///
    /// Waits for the label within one row: the screen's text can also match
    /// across a soft-wrapped row, for example in a frame drawn for the old
    /// width while a resize is still reaching the editor.
    #[track_caller]
    fn label_position(&mut self, label: &str) -> (usize, usize) {
        let deadline = support::deadline();
        loop {
            self.drain();
            if let Some(position) = self.find_label(label) {
                return position;
            }
            assert!(
                Instant::now() < deadline,
                "missing label {label:?}: {}",
                self.parser.screen().contents()
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Open Sessions with the header's session button, whatever name it shows.
    ///
    /// The button sits immediately left of **Tabs**, separated by one cell.
    #[track_caller]
    fn open_sessions(&mut self) {
        // The button appears only once a session is attached, so wait for its
        // closing bracket (or focus marker) next to Tabs rather than for Tabs.
        let deadline = support::deadline();
        let column = loop {
            self.drain();
            let header = self.parser.screen().rows(0, ALL_COLUMNS).next().unwrap();
            if let Some(tabs) = header.find("Tabs")
                && let Some(before) = header[..tabs].strip_suffix(|c| c == '[' || c == '>')
                && let Some(button) = before.strip_suffix(' ')
                && (button.ends_with(']') || button.ends_with('<'))
            {
                // 1-based column of the session button's closing bracket.
                break unicode_width::UnicodeWidthStr::width(button);
            }
            assert!(
                Instant::now() < deadline,
                "no session button: {}",
                self.parser.screen().contents()
            );
            thread::sleep(Duration::from_millis(5));
        };
        self.send(format!("\x1b[<0;{column};1M\x1b[<0;{column};1m").as_bytes());
    }

    /// Send complete SGR button presses over a visible label.
    #[track_caller]
    fn click_label(&mut self, label: &str, count: usize) {
        let (row, column) = self.label_position(label);
        let click = format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m");
        self.send(click.repeat(count).as_bytes());
    }

    /// Press and release the right button over a visible label.
    #[track_caller]
    fn right_click_label(&mut self, label: &str) {
        let (row, column) = self.label_position(label);
        let click = format!("\x1b[<2;{column};{row}M\x1b[<2;{column};{row}m");
        self.send(click.as_bytes());
    }

    /// Click `label` until the screen shows `text`.
    ///
    /// Use this while background loads can still reflow the row under the
    /// pointer: a release that lands after the layout changed is ignored as
    /// stale, as it should be, so the click is repeated on the new layout.
    /// So is a click right after another one there, which cannot act on what
    /// came up in between.
    ///
    /// `text` is checked before every click and the label is looked up on
    /// the current screen without waiting, so a first click that only took
    /// effect late is not followed by a wait for a label that is gone.
    #[track_caller]
    fn click_label_until(&mut self, label: &str, text: &str) {
        let deadline = support::deadline();
        let mut retry = Instant::now();
        loop {
            self.drain();
            if self.parser.screen().contents().contains(text) {
                return;
            }
            // A press whose release was dropped as stale leaves the button
            // focused, drawn as `>Label<` in the same cells.
            let focused = label
                .strip_prefix('[')
                .and_then(|label| label.strip_suffix(']'))
                .map(|label| format!(">{label}<"));
            let target = self
                .find_label(label)
                .or_else(|| focused.as_deref().and_then(|label| self.find_label(label)));
            if Instant::now() >= retry
                && let Some((row, column)) = target
            {
                let click = format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m");
                self.send(click.as_bytes());
                retry = Instant::now() + Duration::from_millis(500);
            }
            thread::sleep(Duration::from_millis(5));
            assert!(
                Instant::now() < deadline,
                "missing {text:?} after clicking {label:?}: {}",
                self.parser.screen().contents()
            );
        }
    }

    /// Send actual bytes a conventional terminal would transmit, once the
    /// visible frame no longer shows the initial settings load running (see
    /// [`Self::await_settings`]).
    ///
    /// ede waits 40 ms for what follows an Escape, and a key within that time
    /// is one with Alt. A test can be that fast: a frame comes in pieces, above
    /// all on macOS, so what it waits for can seem to be there, or to be gone,
    /// before ede has answered.
    #[track_caller]
    fn send(&mut self, bytes: &[u8]) {
        self.await_settings();
        if let Some(escaped) = self.escaped.take() {
            thread::sleep(Duration::from_millis(100).saturating_sub(escaped.elapsed()));
        }
        self.reply(bytes);
        self.escaped = bytes.ends_with(b"\x1b").then(Instant::now);
    }

    /// Answer a terminal query at once, as the terminal itself does. ede
    /// reads such replies whatever its settings state, and acts on some only
    /// within a deadline (a keyboard capability reply within 500 ms of
    /// start), so they must not wait for the settings load as keys do.
    #[track_caller]
    fn reply(&mut self, bytes: &[u8]) {
        let deadline = support::deadline();
        let mut remaining = bytes;
        while !remaining.is_empty() {
            match self.master.write(&remaining[..remaining.len().min(8192)]) {
                Ok(count) => remaining = &remaining[count..],
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.drain();
                    thread::sleep(Duration::from_millis(1));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => panic!("PTY write: {error}"),
            }
            assert!(
                Instant::now() < deadline,
                "terminal input stalled\n{}",
                self.transcript()
            );
        }
    }

    /// The foreground launcher reports its PID before exec; no cross-session ioctl is needed.
    fn editor_pid(&self) -> Pid {
        let text = String::from_utf8_lossy(&self.output);
        let start = text.rfind("EDE_PID:").expect("launcher PID marker") + "EDE_PID:".len();
        let digits: String = text[start..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        Pid::from_raw(digits.parse().unwrap())
    }
    /// Optional kernel-reported lifetime RSS peak, distinct from live ps samples.
    fn report_peak_rss(&self) {
        if std::env::var_os("EDE_BENCH_PEAK_RSS").is_none() {
            return;
        }
        let output = String::from_utf8_lossy(&self.output);
        let line = output
            .lines()
            .find(|line| {
                line.contains("maximum resident set size")
                    || line.contains("Maximum resident set size (kbytes)")
            })
            .expect("time resource report");
        let value = if cfg!(target_os = "macos") {
            line.split_whitespace()
                .next()
                .unwrap()
                .parse::<u64>()
                .unwrap()
                / 1024
        } else {
            line.split(':')
                .next_back()
                .unwrap()
                .trim()
                .parse::<u64>()
                .unwrap()
        };
        eprintln!("kernel_lifetime_peak_editor_RSS_KiB={value}");
    }

    /// Change kernel dimensions and notify the foreground application.
    ///
    /// Either dimension may be zero; the screen model keeps at least one row
    /// and column.
    fn resize(&mut self, width: u16, height: u16) {
        self.parser
            .set_size(screen_extent(height), screen_extent(width));
        let size = Winsize {
            ws_row: height,
            ws_col: width,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: master is a valid PTY fd and size points to a valid winsize value.
        assert_eq!(
            unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ as _, &size) },
            0
        );
        // TIOCSWINSZ itself delivers SIGWINCH to the foreground process group.
    }

    /// Wait without risking a stuck CI process, then inspect final restoration.
    fn wait(&mut self) -> ExitStatus {
        if self.keep_alive {
            self.expect_raw("EDE_EXIT:");
            self.restored = Some(termios::tcgetattr(&self.slave).unwrap());
            self.send(b"\n");
            self.keep_alive = false;
        }
        let deadline = support::deadline();
        loop {
            self.drain();
            if let Some(status) = self.child.try_wait().unwrap() {
                self.drain();
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "process did not exit: {}",
                self.transcript()
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Compare exact captured kernel attributes and output-mode cleanup requests.
    fn assert_restored(&mut self) {
        assert!(
            !self.output.windows(4).any(|window| window == b"\x1b[6n"),
            "application must not query cursor position"
        );
        let restored = self
            .restored
            .clone()
            .unwrap_or_else(|| termios::tcgetattr(&self.slave).unwrap());
        assert_eq!(restored, self.original);
        self.drain();
        self.take_in_all();
        for sequence in [
            "\x1b[?1049l",
            "\x1b[?25h",
            "\x1b[?1000l",
            "\x1b[?2004l",
            "\x1b[?1004l",
        ] {
            assert!(
                self.output
                    .windows(sequence.len())
                    .any(|window| window == sequence.as_bytes()),
                "missing restoration sequence {sequence:?}\n{}",
                self.transcript()
            );
        }
        // The sequences above prove only that each reset was sent once; the
        // final terminal state shows that nothing enabled them again later.
        let screen = self.parser.screen();
        let modes = [
            (screen.alternate_screen(), "alternate screen still active"),
            (screen.hide_cursor(), "cursor left hidden"),
            (
                screen.mouse_protocol_mode() != vt100::MouseProtocolMode::None,
                "mouse reporting left on",
            ),
            (screen.bracketed_paste(), "bracketed paste left on"),
        ];
        for (left_on, problem) in modes {
            assert!(!left_on, "{problem}\n{}", self.transcript());
        }
        // The screen model does not track focus reporting or the keyboard
        // protocol stack, so check that each last enable was undone after it.
        for (enable, disable) in [("\x1b[?1004h", "\x1b[?1004l"), ("\x1b[>1u", "\x1b[<1u")] {
            let last = |sequence: &str| {
                self.output
                    .windows(sequence.len())
                    .rposition(|window| window == sequence.as_bytes())
            };
            if let Some(enabled) = last(enable) {
                assert!(
                    last(disable).is_some_and(|disabled| disabled > enabled),
                    "{disable:?} does not follow the last {enable:?}\n{}",
                    self.transcript()
                );
            }
        }
    }

    /// Save the whole raw output and return its tail for a failure message.
    ///
    /// The full transcript is written to
    /// `CARGO_TARGET_TMPDIR/pty-transcripts/<test>-<pid>.log`, named after
    /// libtest's thread name and the child's process id, and CI uploads that
    /// folder when a job fails. Only the last [`TRANSCRIPT_TAIL`] bytes are
    /// quoted, so a failure does not bury the panic under a megabyte of
    /// escape sequences.
    fn transcript(&self) -> String {
        let directory = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("pty-transcripts");
        let test = thread::current()
            .name()
            .unwrap_or("unnamed")
            .replace("::", "-");
        let path = directory.join(format!("{test}-{}.log", self.child.id()));
        let saved =
            std::fs::create_dir_all(&directory).and_then(|()| std::fs::write(&path, &self.output));
        let tail = &self.output[self.output.len().saturating_sub(TRANSCRIPT_TAIL)..];
        let note = match saved {
            Ok(()) => format!("full transcript: {}", path.display()),
            Err(error) => format!("transcript not saved: {error}"),
        };
        format!(
            "...{}\n[{} bytes of output; {note}]",
            String::from_utf8_lossy(tail),
            self.output.len()
        )
    }

    /// Return once the editor has handled all input sent before this call.
    ///
    /// Use it before asserting that input had no visible effect: without it
    /// such an assertion can pass only because the input was not read yet.
    ///
    /// The editor's single terminal reader reads input bytes, decodes them
    /// and checks the terminal size in turn, queuing each event in order. Once
    /// the kernel's input queue is empty, a size change is queued behind
    /// every event already sent. The barrier makes the terminal one row
    /// taller, waits for the frame drawn at that size, then restores the
    /// height and waits for that frame too.
    ///
    /// Limits: a bare Escape is held for 40 ms in case more bytes follow and
    /// can be decoded after the resize, so wait for its visible effect with
    /// [`Self::expect_absent`] instead. The resize redraws the screen and
    /// ends a pending shortcut capture, so use the barrier only where that
    /// does not change what the test checks.
    #[track_caller]
    fn barrier(&mut self) {
        self.expect_input_read();
        let size = self.parser.screen().size();
        let (height, width) = (size.0.get(), size.1.get());
        for rows in [height + 1, height] {
            let start = self.output.len();
            self.resize(width, rows);
            self.expect_redraw_since(start);
        }
    }

    /// Wait until the editor's terminal reader has read every byte sent, so
    /// the kernel's input queue is empty. The events may not be handled yet.
    #[track_caller]
    fn expect_input_read(&mut self) {
        let deadline = support::deadline();
        loop {
            self.drain();
            // Bytes written to the master reach the slave's input queue
            // asynchronously on Linux, so FIONREAD can read 0 before they
            // arrive. Polling the slave first waits for that hand-off.
            let mut fds = [nix::poll::PollFd::new(
                std::os::fd::AsFd::as_fd(&self.slave),
                nix::poll::PollFlags::POLLIN,
            )];
            nix::poll::poll(&mut fds, nix::poll::PollTimeout::ZERO).unwrap();
            let mut queued: libc::c_int = 0;
            // SAFETY: slave is an open terminal descriptor and queued is a
            // valid c_int for FIONREAD to store the input queue length in.
            let result =
                unsafe { libc::ioctl(self.slave.as_raw_fd(), libc::FIONREAD as _, &mut queued) };
            assert_ne!(result, -1, "FIONREAD: {}", io::Error::last_os_error());
            if queued == 0 {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the editor stopped reading input\n{}",
                self.transcript()
            );
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Resize, then wait until the editor's terminal reader has queued the
    /// new size, so a later resize cannot hide this one.
    ///
    /// The reader checks the size once per pass and reads input in between,
    /// and the editor sees a size only when a check finds it, so two quick
    /// resizes can look like none. Two focus reports, each read before the
    /// next is sent, force a check between them. They have no effect beyond
    /// a redraw. The editor may not have handled the new size yet; later
    /// events are handled after it. Unlike [`Self::barrier`], this works at
    /// sizes where the editor draws nothing.
    #[track_caller]
    fn resize_observed(&mut self, width: u16, height: u16) {
        self.resize(width, height);
        for _ in 0..2 {
            self.send(b"\x1b[I");
            self.expect_input_read();
        }
    }

    /// Wait for a complete frame drawn after a resize, in output after `start`.
    ///
    /// A resize makes the editor clear the screen (`ESC [ J`) before drawing
    /// at the new size.
    #[track_caller]
    fn expect_redraw_since(&mut self, start: usize) {
        let complete = |output: &[u8]| {
            output
                .windows(3)
                .position(|window| window == b"\x1b[J")
                .is_some_and(|cleared| end_of_frames(&output[cleared..]).is_some())
        };
        let deadline = support::deadline();
        loop {
            self.drain();
            if complete(&self.output[start.min(self.output.len())..]) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "no frame after the resize: {}\n{}",
                self.parser.screen().contents(),
                self.transcript()
            );
            thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Where the last whole frame in `output` ends. Every frame ends by hiding the
/// cursor, or by showing it and moving it into place.
fn end_of_frames(output: &[u8]) -> Option<usize> {
    const HIDE: &[u8] = b"\x1b[?25l";
    const SHOW_AND_MOVE: &[u8] = b"\x1b[?25h\x1b[";
    (0..output.len()).rev().find_map(|at| {
        if output[at..].starts_with(HIDE) {
            return Some(at + HIDE.len());
        }
        // The move ends in `H` after `ESC [ row ; column`.
        let place = output[at..].strip_prefix(SHOW_AND_MOVE)?;
        let end = place
            .iter()
            .position(|byte| !byte.is_ascii_digit() && *byte != b';')?;
        (place[end] == b'H').then_some(at + SHOW_AND_MOVE.len() + end + 1)
    })
}

/// A vt100 screen dimension for a terminal dimension, which may be zero.
fn screen_extent(cells: u16) -> NonZeroU16 {
    NonZeroU16::new(cells).unwrap_or(NonZeroU16::MIN)
}

/// A delayed producer is visible before EOF and the same tab saves exact bytes after EOF.
#[test]
fn piped_input_displays_incrementally_and_becomes_editable_at_eof() {
    let directory = tempfile::tempdir().unwrap();
    let destination = directory.path().join("capture.txt");
    let (mut process, mut writer) = piped_editor();
    writer.write_all(b"\xef").unwrap();
    writer.write_all(b"\xbb\xbflead\r").unwrap();
    process.expect("lead");
    process.expect("[Follow: On]");
    process.send(b"X");
    process.expect_status("Document is read-only");
    writer.write_all(b"\n\xf0\x9f").unwrap();
    writer.write_all(b"\x8c\x8d tail").unwrap();
    drop(writer);
    process.expect("Editable scratch");
    process.expect_absent("[Follow:");
    process.send(b"!");
    process.expect("tail!");
    process.send(b"\x13");
    process.expect("Save As");
    process.send(destination.as_os_str().as_encoded_bytes());
    process.send(b"\r");
    process.expect_status("Saved");
    assert_eq!(
        std::fs::read(destination).unwrap(),
        b"\xef\xbb\xbflead\r\n\xf0\x9f\x8c\x8d tail!"
    );
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// What is piped in is in front, also when files are named beside it.
#[test]
fn piped_input_is_in_front_of_named_files() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("named.txt");
    std::fs::write(&file, "text of the file\n").unwrap();
    let (mut process, mut writer) = piped_editor_with_options(&[file.to_str().unwrap()], None);
    writer.write_all(b"text of the pipe\n").unwrap();
    process.expect("text of the pipe");
    process.expect("named.txt");
    process.expect("[Follow: On]");
    drop(writer);
    process.expect("Editable scratch");
    process.send(b"\x1b[19~");
    process.expect("text of the file");
    process.send(b"\x11");
    assert!(process.wait().success());
}

fn piped_editor() -> (PtyChild, File) {
    piped_editor_with_options(&[], None)
}

/// Keep producer bytes on a separate descriptor from keyboard input.
fn piped_editor_with_options(args: &[&str], config: Option<&std::path::Path>) -> (PtyChild, File) {
    use nix::fcntl::{FcntlArg, FdFlag, fcntl};
    let (reader, writer) = nix::unistd::pipe().unwrap();
    for fd in [&reader, &writer] {
        fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).unwrap();
    }
    (
        redirected_editor_with_options(Stdio::from(reader), args, config),
        File::from(writer),
    )
}

fn redirected_editor(input: Stdio) -> PtyChild {
    redirected_editor_with_options(input, &[], None)
}

/// Pass ede's native arguments through the shell wrapper without interpolation.
fn redirected_editor_with_options(
    input: Stdio,
    args: &[&str],
    config: Option<&std::path::Path>,
) -> PtyChild {
    let mut command = Command::new("/bin/sh");
    // Drop the wrapper's pipe reader after launching EDE. Keep only its tty open
    // so Darwin allows the parent test to inspect termios after EDE exits.
    command.args([
        "-c",
        r#"
exec 3<&0 0</dev/tty
"$@" <&3 3<&- &
pid=$!
printf 'EDE_PID:%s\n' "$pid"
exec 3<&-
wait "$pid"
result=$?
printf '\nEDE_EXIT:%s\n' "$result"
read -r _completion
exit "$result"
"#,
        "ede-pipe-test",
        env!("CARGO_BIN_EXE_ede"),
    ]);
    command.args(args);
    let config_root = tempfile::tempdir().unwrap();
    command.env("XDG_CONFIG_HOME", config.unwrap_or(config_root.path()));
    let mut process = PtyChild::spawn_with_input(&mut command, Some(input));
    process.keep_alive = true;
    process
}

/// K06: Safe startup preserves stdin promotion and the normal recovery checkpoint.
#[test]
fn safe_config_stdin_becomes_recoverable_scratch() {
    let (mut process, mut producer) = piped_editor_with_options(&["--safe-config", "--"], None);
    producer.write_all(b"safe stdin input").unwrap();
    process.expect_body("safe stdin input", support::timeout());
    drop(producer);
    process.expect_status("Editable scratch");
    process.send(b"!");
    process.expect_body("safe stdin input!", support::timeout());
    let state = process._state_root.as_ref().unwrap().path().join("state");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();

    let mut reopened =
        PtyChild::editor_with_state(Some("xterm-256color"), ["--safe-config"], Some(&state));
    reopened.choose_session("Session 1");
    reopened.expect_body("safe stdin input!", support::timeout());
    reopened.send(b"\x11");
    assert!(reopened.wait().success());
    reopened.assert_restored();
}

/// Folder stage 01 (F3, F4): `ede DIR` starts in a folder session named after
/// the folder. After relaunch the Sessions list shows its folder, and once the
/// folder is gone the row reports it and Switch is unavailable.
#[test]
fn folder_argument_opens_a_named_folder_session_that_survives_relaunch() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    std::fs::create_dir(&folder).unwrap();
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    // The session button shows the name; it may hold the initial focus (`>project<`).
    process.expect("project");
    process.expect("No open tabs");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();

    let mut reopened =
        PtyChild::editor_with_state(Some("xterm-256color"), [] as [&str; 0], Some(&state));
    reopened.expect("default");
    reopened.expect("No open tabs");
    reopened.open_sessions();
    // Long temporary paths (macOS) are clipped with `…`; check the start.
    let shown: String = folder.display().to_string().chars().take(12).collect();
    reopened.expect(&format!("project  {shown}"));
    reopened.send(b"\x1b");
    reopened.expect_absent("┌ Sessions");
    std::fs::remove_dir(&folder).unwrap();
    reopened.open_sessions();
    reopened.expect("project  ! Folder not found");
    reopened.click_row("project");
    reopened.expect_absent("[Switch]");
    reopened.expect("[Rename]");
    reopened.send(b"\r");
    reopened.expect("Restore the folder or close the session.");
    reopened.send(b"\x1b");
    reopened.expect_absent("┌ Sessions");
    reopened.send(b"\x11");
    assert!(reopened.wait().success());
    reopened.assert_restored();
}

/// Folders stage 07 (A1): `--follow DIR` from a terminal is the same usage
/// error as a folder with piped input. It exits with status 2 before any
/// session is created, instead of opening an empty session whose follower
/// reports that it cannot open the folder.
#[test]
fn follow_of_a_folder_is_a_usage_error() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    std::fs::create_dir(&folder).unwrap();
    let mut process = PtyChild::editor_with_state(
        Some("xterm-256color"),
        [std::ffi::OsStr::new("--follow"), folder.as_os_str()],
        Some(&state),
    );
    process.expect_raw("a folder cannot be opened with piped input or --follow");
    assert_eq!(process.wait().code(), Some(2));
    assert!(!state.exists(), "the usage error touched the profile");
}

/// Folders stage 02: the side panel shows the tree, opens a file from the
/// keyboard, and its expanded folders, width and open tab come back after
/// Quit and relaunch.
#[test]
fn folder_panel_opens_files_and_restores_after_relaunch() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    std::fs::create_dir_all(folder.join("src")).unwrap();
    std::fs::write(folder.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(folder.join("README.md"), "panel readme body\n").unwrap();
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    process.expect("> src");
    process.expect("- README.md");
    // Ctrl+T focuses the panel; Right expands `src`.
    process.send(b"\x14");
    process.send(b"\x1b[C");
    process.expect("v src");
    process.expect("  - main.rs");
    // End selects README.md and Enter opens it.
    process.send(b"\x1b[F");
    process.send(b"\r");
    process.expect("panel readme body");
    // Opening the first tab focused the document. Ctrl+T returns to the
    // panel, where Alt+Right widens it by two columns: 20 -> 22.
    process.send(b"\x14");
    process.send(b"\x1b[1;3C");
    let deadline = support::deadline();
    loop {
        process.drain();
        let divider = process
            .parser
            .screen()
            .rows(0, ALL_COLUMNS)
            .nth(5)
            .and_then(|row| row.chars().nth(22));
        if divider == Some('│') {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "{}",
            process.parser.screen().contents()
        );
        thread::sleep(Duration::from_millis(5));
    }
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();

    let mut reopened =
        PtyChild::editor_with_state(Some("xterm-256color"), [] as [&str; 0], Some(&state));
    reopened.expect("No open tabs");
    reopened.open_sessions();
    reopened.click_row("project");
    reopened.send(b"\r");
    reopened.expect("v src");
    reopened.expect("  - main.rs");
    reopened.expect("panel readme body");
    reopened.send(b"\x11");
    assert!(reopened.wait().success());
    reopened.assert_restored();
}

/// Stage 03: Ctrl+R renames in place and Shift+F10 creates a file that opens in a tab.
#[test]
fn folder_panel_renames_and_creates_entries() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("README.md"), "renamed body\n").unwrap();
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    process.expect("- README.md");
    // Ctrl+T focuses the panel, End selects README.md, Ctrl+R opens the
    // field with the stem selected, so typing replaces only `README`.
    process.send(b"\x14");
    process.send(b"\x1b[F");
    process.send(b"\x12");
    process.send(b"NOTES\r");
    process.expect("- NOTES.md");
    let deadline = support::deadline();
    while !folder.join("NOTES.md").exists() {
        assert!(Instant::now() < deadline, "rename did not reach the disk");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(!folder.join("README.md").exists());
    // Shift+F10 opens the menu for the selection; Enter picks New File.
    process.send(b"\x1b[21;2~");
    process.expect("New Folder");
    process.send(b"\r");
    process.send(b"todo.txt\r");
    process.expect("- todo.txt");
    // The new file opens in a focused tab.
    process.expect("todo.txt ×");
    assert_eq!(std::fs::read(folder.join("todo.txt")).unwrap(), b"");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A name longer than the file system allows is sent and refused by the
/// file system, and the reason shows under the field, which stays open
/// with the name; nothing is renamed. On Linux, a name that is not UTF-8
/// and is longer as shown (U+FFFD for each invalid sequence) than on disk
/// renames, keeping its bytes.
#[test]
fn folder_panel_leaves_name_length_to_the_file_system() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("README.md"), "body\n").unwrap();
    #[cfg(target_os = "linux")]
    let lossy = {
        use std::os::unix::ffi::OsStringExt;
        // Sorts after README.md, so End selects it.
        let mut bytes = b"z".to_vec();
        bytes.extend_from_slice(&[0xE9; 100]);
        let name = std::ffi::OsString::from_vec(bytes.clone());
        std::fs::write(folder.join(&name), "lossy\n").unwrap();
        bytes
    };
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    process.expect("- README.md");
    // Ctrl+T focuses the panel, Home selects README.md, Ctrl+R selects its
    // stem, which 300 typed letters replace.
    process.send(b"\x14");
    process.send(b"\x1b[H");
    process.send(b"\x12");
    process.send("a".repeat(300).as_bytes());
    process.send(b"\r");
    process.expect("Name too long.");
    assert!(folder.join("README.md").exists(), "nothing was renamed");
    // The field is still open with the name: Escape closes it.
    process.send(b"\x1b");
    process.expect_absent("Name too long.");
    process.expect("- README.md");
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        // End selects the lossy name; End in the field moves past it.
        process.send(b"\x1b[F");
        process.send(b"\x12");
        process.send(b"\x1b[F");
        process.send(b".txt\r");
        let mut renamed = lossy.clone();
        renamed.extend_from_slice(b".txt");
        let deadline = support::deadline();
        loop {
            let names: Vec<Vec<u8>> = std::fs::read_dir(&folder)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().as_bytes().to_vec())
                .collect();
            if names.contains(&renamed) {
                assert!(!names.contains(&lossy));
                break;
            }
            assert!(
                Instant::now() < deadline,
                "rename did not reach the disk: {names:?}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A file that cannot open shows an alert whose button says **Dismiss**,
/// highlighted over exactly its label; dismissing leaves the failed tab,
/// and **Close Tab** closes it.
#[test]
fn an_open_failure_alert_is_dismissed() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("blob.bin"), b"\0\x01\x02binary\0").unwrap();
    std::fs::write(folder.join("other.bin"), b"\0\x01\x02binary\0").unwrap();
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    process.expect("- blob.bin");
    process.click_label("blob.bin", 2);
    process.expect("Cannot open binary file");
    process.expect(">Dismiss<");
    let (row, column) = process.label_position(">Dismiss<");
    let after = process
        .parser
        .screen()
        .cell(row as u16 - 1, (column + 8) as u16)
        .unwrap()
        .inverse();
    assert!(!after, "highlight runs past the button");
    process.expect("[Close Tab]");
    process.send(b"\r");
    process.expect_absent(">Dismiss<");
    process.expect("! blob.bin");
    // Another binary file: Close Tab closes its tab and keeps the first.
    process.click_label("- other.bin", 2);
    process.expect(">Dismiss<");
    process.click_label("[Close Tab]", 1);
    process.expect_absent(">Dismiss<");
    process.expect("! blob.bin ×");
    process.expect_absent("other.bin ×");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// The orange tab on the divider collapses the panel, and the tab on the
/// strip reopens it; either of a tab's two cells works.
#[test]
fn folder_panel_tabs_collapse_and_reopen() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("abcdef.txt"), "body\n").unwrap();
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    process.expect("- abcdef.txt");
    let (row, column) = process.label_position("‹");
    let screen = process.parser.screen();
    let background = |column: usize| {
        screen
            .cell(row as u16 - 1, column as u16 - 1)
            .unwrap()
            .bgcolor()
    };
    assert_eq!(background(column), vt100::Color::Idx(166));
    assert_eq!(background(column - 1), vt100::Color::Idx(166));
    assert_eq!(background(column + 1), vt100::Color::Default, "gutter");
    // The tab's first cell, in the panel's last column.
    process.send(format!("\x1b[<0;{};{row}M\x1b[<0;{};{row}m", column - 1, column - 1).as_bytes());
    process.expect_absent("abcdef.txt");
    let (row, column) = process.label_position("›");
    assert_eq!(column, 2, "the arrow is in the tab's outer cell");
    // The tab's first cell, on the strip.
    let column = column - 1;
    process.send(format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m").as_bytes());
    process.expect("- abcdef.txt");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A rename chosen from the right-click menu edits the field as typed:
/// Backspace deletes the selected stem, the row shows only the new name,
/// and Enter renames the file without opening it.
#[test]
fn folder_panel_menu_rename_edits_and_commits() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("abcdef.txt"), "body\n").unwrap();
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    process.expect("- abcdef.txt");
    let (row, column) = process.label_position("abcdef.txt");
    // Pointer motion, then a right press and release, as terminals send them.
    process.send(
        format!("\x1b[<35;{column};{row}M\x1b[<2;{column};{row}M\x1b[<2;{column};{row}m")
            .as_bytes(),
    );
    process.expect("New Folder");
    process.click_label("Rename", 1);
    process.expect_absent("New Folder");
    process.send(b"\x7f");
    process.expect_absent("abcdef");
    process.send(b"a_b");
    process.expect("- a_b.txt");
    // Nothing of the old name is left on the row.
    let screen = process.parser.screen().contents();
    let row = screen
        .lines()
        .find(|row| row.contains("- a_b.txt"))
        .unwrap();
    let shown = row.split('│').next().unwrap().trim();
    assert_eq!(shown, "- a_b.txt", "{screen}");
    process.send(b"\r");
    let deadline = support::deadline();
    while !folder.join("a_b.txt").exists() {
        assert!(
            Instant::now() < deadline,
            "rename did not reach the disk: {}",
            process.parser.screen().contents()
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert!(!folder.join("abcdef.txt").exists());
    process.expect("No open tabs");
    // Select the file with a click, then Ren: Enter renames it, and a
    // second Enter (now in the tree) is what opens it.
    process.click_label("a_b.txt", 1);
    // Wait for the selection's redraw: a press made on the layout before it
    // is (rightly) ignored as stale.
    let deadline = support::deadline();
    loop {
        process.drain();
        let (row, column) = process.label_position("a_b.txt");
        let screen = process.parser.screen();
        if screen
            .cell(row as u16 - 1, column as u16 - 1)
            .is_some_and(|cell| cell.inverse())
        {
            break;
        }
        assert!(Instant::now() < deadline, "the row was not selected");
        thread::sleep(Duration::from_millis(5));
    }
    process.click_label("[Ren]", 1);
    process.send(b"\x7fc");
    process.expect("- c.txt");
    process.send(b"\r");
    let deadline = support::deadline();
    while !folder.join("c.txt").exists() {
        assert!(Instant::now() < deadline, "second rename did not land");
        thread::sleep(Duration::from_millis(5));
    }
    // Ctrl+N is handled after the rename's Enter: once its scratch tab
    // shows, a tab the rename had opened would show too.
    process.send(b"\x0e");
    process.expect("Untitled 1");
    process.drain();
    let screen = process.parser.screen().contents();
    assert!(
        !screen.contains("c.txt ×") && !screen.contains("a_b.txt ×"),
        "the rename opened a tab:\n{screen}"
    );
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// D1 (terminal): Delete in the panel confirms with a count, Escape backs
/// out, and Delete removes the folder and its row.
#[test]
fn folder_panel_deletes_after_confirmation() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    std::fs::create_dir_all(folder.join("build/obj")).unwrap();
    std::fs::write(folder.join("build/obj/out.o"), "o").unwrap();
    std::fs::write(folder.join("build/log.txt"), "l").unwrap();
    std::fs::write(folder.join("README.md"), "body\n").unwrap();
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    process.expect("- README.md");
    // Ctrl+T focuses the panel, Home selects `build`, Delete asks.
    process.send(b"\x14");
    process.send(b"\x1b[H");
    process.send(b"\x1b[3~");
    process.expect("2 files and 1 subfolder");
    process.expect(">Cancel<");
    // Escape backs out; nothing changes.
    process.send(b"\x1b");
    process.expect_absent("2 files and 1 subfolder");
    assert!(folder.join("build/obj/out.o").exists());
    // Delete again, move to Delete and confirm.
    process.send(b"\x1b[3~");
    process.expect("2 files and 1 subfolder");
    process.send(b"\t");
    process.expect(">Delete<");
    process.send(b"\r");
    process.expect("Deleted build.");
    let deadline = support::deadline();
    while folder.join("build").exists() {
        assert!(Instant::now() < deadline, "build was not deleted");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(folder.join("README.md").exists());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Stage 05: links are marked, outside changes appear by polling, and a
/// root that vanishes is reported and comes back.
#[test]
fn folder_panel_follows_links_and_outside_changes() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    let moved = root.path().join("moved");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("README.md"), "body\n").unwrap();
    std::os::unix::fs::symlink("README.md", folder.join("notes")).unwrap();
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    process.expect("- notes →");
    std::fs::write(folder.join("added.txt"), "").unwrap();
    process.expect("- added.txt");
    std::fs::rename(&folder, &moved).unwrap();
    process.expect("Folder not found:");
    process.expect("[Retry]");
    std::fs::rename(&moved, &folder).unwrap();
    process.expect_absent("Folder not found:");
    process.expect("- added.txt");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Current session in a folder session, in a real terminal: Find lists an
/// open tab's unsaved match first and then the matches in files that are
/// not open. Replace All counts the tabs and unopened files for its
/// confirmation, opens each affected file as a tab, changes it there and
/// writes nothing to disk.
#[test]
fn folder_session_search_lists_and_replaces_in_unopened_files() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    std::fs::create_dir_all(folder.join("sub")).unwrap();
    let files = [
        ("sub/deep.txt", "x needle needle\n"),
        ("alpha.txt", "needle one\n"),
        ("zeta.txt", "zzz\n"),
    ];
    for (name, text) in files {
        std::fs::write(folder.join(name), text).unwrap();
    }
    let unchanged = |when: &str| {
        for (name, text) in files {
            let disk = std::fs::read_to_string(folder.join(name)).unwrap();
            assert_eq!(disk, text, "{name} {when}");
        }
    };
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    process.expect("- zeta.txt");
    // Ctrl+T focuses the panel; End selects zeta.txt and Enter opens it.
    process.send(b"\x14");
    process.send(b"\x1b[F");
    process.send(b"\r");
    process.expect_body("zzz", support::timeout());
    // A click puts the caret at the start of the document. The typed
    // match exists only in the tab, not in the file.
    process.click_label("zzz", 1);
    process.expect_status("Ln 1, Col 1");
    process.send(b"needle ");
    process.expect_body("needle zzz", support::timeout());
    process.expect("* zeta.txt");

    // Ctrl+H opens Find & Replace on its Find field. Three rows down are
    // the options; Right expands them and the sixth is the scope.
    process.send(b"\x08");
    process.expect(">Find:");
    process.send(&b"\x1b[B".repeat(3));
    process.expect(">› Options");
    process.send(b"\x1b[C");
    process.send(&b"\x1b[B".repeat(6));
    process.expect(">Current tab<");
    process.send(b"\r");
    process.expect(">Current session<");
    process.send(&b"\x1b[A".repeat(8));
    process.expect(">Replace:");
    process.send(b"N");
    process.expect("Replace: N");
    process.send(b"\x1b[A");
    process.expect(">Find:");
    process.send(b"needle\r");

    // The tab's unsaved match is listed first, then the unopened files in
    // tree order (the fourth match, in alpha.txt, is below the list's rows).
    process.expect("1 of 4 matches");
    process.expect("1:1 zeta.txt");
    process.expect("1:3 sub/deep.txt");
    process.expect("1:10 sub/deep.txt");

    // Find moved the focus to the results. Tab returns to the Find field;
    // Replace All is two rows down, right of Replace Next.
    process.expect_absent(">Find:");
    process.send(b"\t");
    process.expect(">Find:");
    process.send(b"\x1b[B");
    process.expect(">Replace:");
    process.send(b"\x1b[B");
    process.expect(">Replace Next<");
    process.send(b"\x1b[C");
    process.expect(">Replace All<");
    process.send(b"\r");
    process.expect("Replace all — confirm scope");
    process.expect("Replace 4 matches in 1 tab and 2 unopened files?");
    process.expect("Unopened files open as tabs; one undo step each; no disk save.");
    process.expect(">Cancel<");
    unchanged("before the confirmation is accepted");
    // Left moves from Cancel to Replace All.
    process.send(b"\x1b[D\r");
    process.expect("4 occurrences processed; 3 changed documents");
    // Both files are open as modified tabs after the tab that was open.
    process.expect("* zeta.txt ×│* deep.txt ×│* alpha.txt ×│");
    process.expect_body("N zzz", support::timeout());
    unchanged("after Replace All");

    // Close the window and visit the opened tabs: F8 is the next tab.
    process.send(b"\x1b");
    process.expect_absent("Options");
    process.send(b"\x1b[19~");
    process.expect_body("x N N", support::timeout());
    process.send(b"\x1b[19~");
    process.expect_body("N one", support::timeout());
    unchanged("after visiting the tabs");

    // Quit asks about each modified file; Tab, Tab, Enter discards it.
    process.send(b"\x11");
    for name in ["zeta.txt", "deep.txt", "alpha.txt"] {
        process.expect_quit_confirmation(name);
        process.send(b"\t\t\r");
    }
    assert!(process.wait().success());
    process.assert_restored();
    unchanged("after Quit");
}

/// T12: a dirty tab keeps its text, caret and history while its folder
/// session root is missing and after Retry restores the expanded tree;
/// the disk is untouched until Save.
#[test]
fn folder_root_loss_preserves_a_dirty_tab() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    let moved = root.path().join("moved");
    std::fs::create_dir_all(folder.join("src")).unwrap();
    std::fs::write(folder.join("src/main.rs"), "fn main() {}\n").unwrap();
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    process.expect("> src");
    // Expand `src`, open main.rs and type at its start.
    process.send(b"\x14");
    process.send(b"\x1b[C");
    process.expect("  - main.rs");
    process.send(b"\x1b[F");
    process.send(b"\r");
    process.expect_body("fn main() {}", support::timeout());
    // A click puts the caret at the start of the document.
    process.click_label("fn main() {}", 1);
    process.expect_status("Ln 1, Col 1");
    process.send(b"ab");
    process.expect_body("abfn main() {}", support::timeout());
    process.expect_status("Ln 1, Col 3");
    process.expect("* main.rs");

    std::fs::rename(&folder, &moved).unwrap();
    process.expect("Folder not found:");
    process.expect("[Retry]");
    process.expect_body("abfn main() {}", support::timeout());
    // The caret stays after "ab". The status row cannot show it here: the
    // tab's refresh error takes the row while the file is gone.
    let (row, column) = process.label_position("abfn main");
    process.expect_visible_cursor((row as u16 - 1, column as u16 + 1));
    // Still modified (*), and marked for attention (!) while its file is gone.
    process.expect("*! main.rs");
    assert_eq!(
        std::fs::read(moved.join("src/main.rs")).unwrap(),
        b"fn main() {}\n"
    );

    std::fs::rename(&moved, &folder).unwrap();
    // Retry, if it is still offered: polling may restore the panel first,
    // so the button is looked up on the current screen without waiting.
    process.drain();
    if let Some((row, column)) = process.find_label("[Retry]") {
        process.send(format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m").as_bytes());
    }
    process.expect_absent("Folder not found:");
    process.expect("v src");
    process.expect("  - main.rs");
    process.expect_body("abfn main() {}", support::timeout());
    process.expect_status("Ln 1, Col 3");
    process.expect("* main.rs");
    assert_eq!(
        std::fs::read(folder.join("src/main.rs")).unwrap(),
        b"fn main() {}\n"
    );

    // Focus the document by clicking where the caret already is (after
    // "ab"): a lone Escape would need a pause that a slow runner can lose.
    let (row, column) = process.label_position("abfn main");
    process.send(format!("\x1b[<0;{};{row}M\x1b[<0;{};{row}m", column + 2, column + 2).as_bytes());
    process.expect_status("Ln 1, Col 3");
    // Undo, Redo and Save act on the edit only.
    process.send(b"\x1a");
    process.expect_absent("abfn");
    process.expect_body("fn main() {}", support::timeout());
    process.send(b"\x19");
    process.expect_body("abfn main() {}", support::timeout());
    process.send(b"\x13");
    process.expect_status("Saved");
    process.expect_absent("* main.rs");
    assert_eq!(
        std::fs::read(folder.join("src/main.rs")).unwrap(),
        b"abfn main() {}\n"
    );
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// K07: a live reload reaches a stdin scratch even when the producer closes concurrently.
#[test]
fn settings_checkpoint_interval_reaches_promoted_stdin() {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("ede/config.toml");
    std::fs::create_dir(config.parent().unwrap()).unwrap();
    let configure = |seconds| {
        std::fs::write(
            &config,
            format!("[recovery]\ncheckpoint_interval_seconds = {seconds}"),
        )
        .unwrap()
    };
    configure(30);
    let (mut process, mut producer) = piped_editor_with_options(&[], Some(root.path()));
    producer.write_all(b"cadence applies to stdin").unwrap();
    process.expect_body("cadence applies to stdin", support::timeout());
    process.expect_status("User config");
    configure(1);
    run_action(&mut process, "Settings", 1);
    let started = Instant::now();
    drop(producer);
    process.expect_status("Editable scratch");
    process.send(b"!");
    process.expect_body("cadence applies to stdin!", support::timeout());
    process.expect_status("Scratch checkpoint retained");
    assert!(started.elapsed() < Duration::from_secs(4));
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

#[test]
fn redirected_file_stdin_reads_from_inherited_position_and_escapes_controls() {
    use std::io::{Seek, SeekFrom};
    let input = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(input.path(), b"ignored\nvisible-\x1b[31m-text").unwrap();
    let mut file = input.reopen().unwrap();
    file.seek(SeekFrom::Start(8)).unwrap();
    let mut process = redirected_editor(Stdio::from(file));
    process.expect("visible-<U+001B>[31m-text");
    assert!(!process.parser.screen().contents().contains("ignored"));
    process.expect_status("Editable scratch");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

#[test]
fn pipe_reports_hangup_and_releases_idle_producer() {
    let (mut process, mut writer) = piped_editor();
    writer.write_all(b"idle stream marker").unwrap();
    process.expect("idle stream marker");
    nix::sys::signal::kill(process.editor_pid(), nix::sys::signal::Signal::SIGHUP).unwrap();
    assert_eq!(process.wait().code(), Some(129));
    process.assert_restored();
    assert_eq!(
        writer.write(b"after hangup").unwrap_err().kind(),
        io::ErrorKind::BrokenPipe
    );
}

/// Retained Find continues to the next occurrence even when appends stale its decorations.
#[test]
fn live_find_advances_after_append() {
    let (mut process, mut writer) = piped_editor();
    writer.write_all(b"stream item one\n").unwrap();
    process.expect("stream item one");
    process.send(b"\x06");
    process.expect("Find:");
    process.send(b"item\r");
    process.expect("1 matches");
    process.expect_status("Ln 1, Col 8");
    writer.write_all(b"stream item two\n").unwrap();
    process.expect("Results stale");
    process.click_label("[Next]", 1);
    process.expect_status("Ln 2, Col 8");
    drop(writer);
    process.expect_status("Editable scratch");
    process.send(b"\x1b");
    process.expect_absent("Find:");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Stage 08 release probe with a gated producer and a companion editable tab.
#[test]
#[ignore = "1 GiB retained stream; run explicitly with EDE_BENCH_CORPUS=ordinary|dense|long"]
fn sustained_piped_capture_benchmark() {
    use std::sync::mpsc;

    let mib = std::env::var("EDE_BENCH_MIB")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(1024);
    let corpus = std::env::var("EDE_BENCH_CORPUS").unwrap_or_else(|_| "ordinary".into());
    let launch = Instant::now();
    let (mut process, mut writer) = piped_editor();
    writer.write_all(b"first stream marker").unwrap();
    process.expect_body("first stream marker", support::timeout());
    let pid = process.editor_pid();
    let first_text = launch.elapsed();
    let (allow, proceed) = mpsc::sync_channel(0);
    let producer = thread::spawn(move || {
        let mut block = [b'x'; 64 << 10];
        let stride = match corpus.as_str() {
            "ordinary" => 128,
            "dense" => 2,
            "long" => block.len() + 1,
            _ => panic!("unknown corpus"),
        };
        for line in block.chunks_exact_mut(stride) {
            *line.last_mut().unwrap() = b'\n';
        }
        proceed.recv().unwrap();
        for _ in 0..mib * 16 {
            writer.write_all(&block).unwrap();
        }
        writer.write_all(b"last stream marker").unwrap();
        writer
    });
    let sustained = Instant::now();
    allow.send(()).unwrap();
    process.send(b"\x0e");
    process.expect_status("Ready");
    let mut max_input = Duration::ZERO;
    for (index, letter) in b"companion".iter().enumerate() {
        let began = Instant::now();
        process.send(&[*letter]);
        process.expect_body(
            std::str::from_utf8(&b"companion"[..=index]).unwrap(),
            support::timeout(),
        );
        max_input = max_input.max(began.elapsed());
    }
    process.send(b"\x1b[18~");
    let deadline = Instant::now() + Duration::from_secs(180);
    let mut sampled = Instant::now();
    let mut peak_rss = 0;
    let mut peak_fds = 0;
    while !producer.is_finished() {
        process.reset_output();
        if sampled.elapsed() >= Duration::from_millis(100) {
            sampled = Instant::now();
            let output = Command::new("ps")
                .args(["-o", "rss=", "-p", &pid.to_string()])
                .output()
                .unwrap();
            if let Ok(rss) = String::from_utf8_lossy(&output.stdout)
                .trim()
                .parse::<u64>()
            {
                peak_rss = peak_rss.max(rss);
            }
            if let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) {
                peak_fds = peak_fds.max(fds.count());
            }
        }
        assert!(
            Instant::now() < deadline,
            "producer blocked for more than three minutes"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let writer = producer.join().unwrap();
    process.expect_body("last stream marker", Duration::from_secs(60));
    let transferred = sustained.elapsed();
    process.send(b"\x06");
    process.expect("Find:");
    process.send(b"last stream marker\r");
    process.expect_body("1 matches", Duration::from_secs(120));
    let eof = Instant::now();
    drop(writer);
    process.expect_status("Editable scratch");
    let adopted = eof.elapsed();
    eprintln!(
        "stream_MiB={mib} first_text_ms={:.3} throughput_MiB_s={:.2} max_companion_input_ms={:.3} eof_adoption_ms={:.3} sampled_rss_KiB={peak_rss} proc_fd_high_water={peak_fds}",
        first_text.as_secs_f64() * 1000.0,
        mib as f64 / transferred.as_secs_f64(),
        max_input.as_secs_f64() * 1000.0,
        adopted.as_secs_f64() * 1000.0
    );
    // Bench state is disposable. Avoid timing the separate recovery checkpoint on exit.
    nix::sys::signal::kill(pid, nix::sys::signal::Signal::SIGTERM).unwrap();
    assert_eq!(process.wait().code(), Some(143));
    process.assert_restored();
}

/// Cancel keeps the idle source available. Confirmed Close promptly drops the read end.
#[test]
fn idle_pipe_close_confirms_and_releases_producer() {
    let (mut process, mut writer) = piped_editor();
    writer.write_all(b"first marker\n").unwrap();
    process.expect("first marker");
    process.send(b"\x17");
    process.expect("discard retained stream history");
    process.send(b"\x1b");
    process.expect_absent("discard retained stream history");
    writer.write_all(b"after cancel\n").unwrap();
    process.expect("after cancel");
    process.send(b"\x17");
    process.expect("discard retained stream history");
    process.send(b"\x1b[Z\r");
    process.expect("No open tabs");
    let deadline = support::deadline();
    loop {
        match writer.write(b"x") {
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => break,
            Ok(1) if Instant::now() < deadline => thread::sleep(Duration::from_millis(5)),
            result => panic!("closed stream did not release its reader: {result:?}"),
        }
    }
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Pathname rotation retains the old generation and never joins separate partial lines.
#[test]
fn pathname_follow_keeps_old_text_and_separates_rotated_text() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("current.log");
    let old = directory.path().join("old.log");
    std::fs::write(&path, b"old line\npartial\r").unwrap();
    let mut process = PtyChild::editor_with_args(
        Some("xterm-256color"),
        [std::ffi::OsStr::new("--follow"), path.as_os_str()],
    );
    process.expect("partial");
    process.expect_status("Waiting for more");
    std::fs::rename(&path, &old).unwrap();
    std::fs::write(&path, b"\xef\xbb\xbfnew generation\n").unwrap();
    process.expect("new generation");
    process.expect("partial<U+000D>");
    assert_eq!(std::fs::read(&old).unwrap(), b"old line\npartial\r");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"\xef\xbb\xbfnew generation\n"
    );
    process.send(b"\x11");
    process.expect("discard retained stream history");
    process.send(b"\x1b[Z\r");
    assert!(process.wait().success());
    process.assert_restored();
}

/// K06: A following tab is still read-only and retains its Quit confirmation.
#[test]
fn safe_config_follow_uses_ordinary_stream_guards() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("history.log");
    let bytes = b"retained history\n";
    std::fs::write(&source, bytes).unwrap();
    let mut process = PtyChild::editor_with_args(
        Some("xterm-256color"),
        [
            std::ffi::OsStr::new("--safe-config"),
            std::ffi::OsStr::new("--follow"),
            source.as_os_str(),
        ],
    );
    process.expect_body("retained history", support::timeout());
    process.send(b"X");
    process.expect_status("Document is read-only");
    process.send(b"\x11");
    process.expect("discard retained stream history");
    process.send(b"\x1b");
    process.expect_absent("discard retained stream history");
    process.send(b"\x11");
    process.expect("discard retained stream history");
    process.send(b"\x1b[Z\r");
    assert!(process.wait().success());
    process.assert_restored();
    assert_eq!(std::fs::read(source).unwrap(), bytes);
}

/// N7: why a key was refused stays on the status row while the followed file
/// grows, which updates the row's byte count each time, and goes with the
/// next key. So does the result of a tab command.
#[test]
fn a_notice_outlasts_the_updates_of_a_followed_file() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("app.log");
    std::fs::write(&source, "line 0\n").unwrap();
    let mut process = PtyChild::editor_with_args(
        Some("xterm-256color"),
        [std::ffi::OsStr::new("--follow"), source.as_os_str()],
    );
    process.expect_status("Waiting for more · 7 bytes");
    let mut log = File::options().append(true).open(&source).unwrap();
    let mut lines = 1;
    for notice in ["Document is read-only", "Pinned app.log"] {
        if notice.starts_with("Pinned") {
            run_action(&mut process, "Tabs", 3);
        } else {
            // Ctrl+S: a followed file is read-only.
            process.send(b"\x13");
        }
        process.expect_status(notice);
        for line in lines..lines + 3 {
            writeln!(log, "line {line}").unwrap();
            process.expect_body(&format!("line {line}"), support::timeout());
            assert!(
                process.status_contains(notice),
                "{notice} went with line {line}: {}",
                process.parser.screen().contents()
            );
        }
        lines += 3;
        process.send(b"\x1b[D");
        process.expect_status(&format!("Waiting for more · {} bytes", 7 * lines));
    }
    process.send(b"\x11");
    process.expect("discard retained stream history");
    process.send(b"\x1b[Z\r");
    assert!(process.wait().success());
}

/// Issue 56, for a file that is opened as usual: `Changed on disk; refreshing`
/// and `Refreshed from disk` leave a notice, also when they were said before.
#[test]
fn a_notice_outlasts_the_refresh_of_a_changed_file() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let log = folder.join("app.log");
    std::fs::write(&log, "line 0\n").unwrap();
    std::os::unix::fs::symlink(".", folder.join("loop")).unwrap();
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    process.expect("> loop → loop");
    process.expect("- app.log");
    process.send(b"\x14\x1b[B\r");
    process.expect_body("line 0", support::timeout());
    process.expect_status("Ready");
    let mut file = File::options().append(true).open(&log).unwrap();
    writeln!(file, "line 1").unwrap();
    process.expect_body("line 1", support::timeout());
    process.expect_status("Refreshed from disk");
    process.click_label("loop →", 1);
    process.send(b"\r");
    process.expect_status("loop leads back to a folder above it.");
    for line in 2..=3 {
        writeln!(file, "line {line}").unwrap();
        process.expect_body(&format!("line {line}"), support::timeout());
        assert!(
            process.status_contains("loop leads back to a folder above it."),
            "the notice went with line {line}: {}",
            process.parser.screen().contents()
        );
    }
    process.send(b"\x1b[A");
    process.expect_status("Refreshed from disk");
    // With local edits the file waits. That is news, once: an edit after it,
    // and the next look at the file, leave the reason in the row.
    process.click_label("line 0", 1);
    process.send(b"x");
    process.expect_body("x", support::timeout());
    writeln!(file, "line 4").unwrap();
    process.expect_status("Changed on disk; local edits preserved");
    process.send(b"y");
    process.click_label("loop →", 1);
    process.send(b"\r");
    process.expect_status("loop leads back to a folder above it.");
    let looks = Instant::now() + Duration::from_secs(2);
    while Instant::now() < looks {
        process.drain();
        assert!(
            process.status_contains("loop leads back to a folder above it."),
            "the notice went with an old warning: {}",
            process.parser.screen().contents()
        );
        thread::sleep(Duration::from_millis(5));
    }
    process.send(b"\x11");
    process.expect("Unsaved");
    process.send(b"\x1b[Z\r");
    assert!(process.wait().success());
}

/// What another window types into a shared scratch leaves a notice. That it
/// closed the session replaces it: the text here is gone.
#[test]
fn a_notice_outlasts_a_peers_typing_but_not_its_close() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("state");
    let launch = || {
        let none = std::iter::empty::<&str>();
        PtyChild::editor_with_state(Some("xterm-256color"), none, Some(&profile))
    };
    let mut editor = launch();
    editor.expect_status("No open tabs");
    editor.open_sessions();
    editor.click_label("[New]", 1);
    editor.expect("New session");
    editor.send(b"Work\r");
    editor.expect_absent("New session");
    editor.new_scratch();
    editor.send(b"one ");
    let mut peer = launch();
    peer.expect_status("No open tabs");
    // A tab in `default`, so that another tab comes to the front.
    peer.new_scratch();
    peer.choose_session("Work");
    peer.expect_body("one", support::timeout());
    // Ctrl+T without a folder.
    peer.send(b"\x14");
    peer.expect_status("Not a folder session.");
    editor.send(b"two ");
    peer.expect_body("two", support::timeout());
    assert!(
        peer.status_contains("Not a folder session."),
        "the notice went: {}",
        peer.parser.screen().contents()
    );
    editor.open_sessions();
    editor.click_label("[Close Session]", 1);
    editor.expect("Close Work");
    editor.click_label("[Discard All]", 1);
    editor.click_label("[Confirm]", 1);
    editor.expect_status("Closed Work");
    peer.expect_status("Work was closed. Switched to default.");
    for mut process in [peer, editor] {
        process.send(b"\x11");
        assert!(process.wait().success());
    }
}

/// K06: with --, a leading dash is part of the filename even in safe mode.
#[test]
fn safe_config_opens_literal_dash_prefixed_path() {
    let mut source = tempfile::NamedTempFile::with_prefix_in("-ede-dash-", ".").unwrap();
    source.write_all(b"dash path contents").unwrap();
    let mut process = PtyChild::editor_with_args(
        Some("xterm-256color"),
        [
            std::ffi::OsStr::new("--safe-config"),
            std::ffi::OsStr::new("--"),
            source.path().file_name().unwrap(),
        ],
    );
    process.expect_body("dash path contents", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
    assert_eq!(std::fs::read(source.path()).unwrap(), b"dash path contents");
}

/// K02: apply bindings at dispatch and preserve document-save and dirty-Quit guards.
#[test]
fn general_config_changes_save_quit_and_search_focus_routes() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("ede");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[keybindings.global]\nsave = ['F9']\nquit = ['Ctrl+B']\n\
         [keybindings.editor]\nfocus_search = ['F10']\nmove_right = ['Alt+Right']\nselect_right = ['F12']\n\
         [keybindings.search]\nfocus_editor = ['F11']\nfield_backspace = ['Ctrl+D']\n",
    )
    .unwrap();
    let source = directory.path().join("source.txt");
    std::fs::write(&source, b"original").unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [&source],
        None,
        Some(directory.path()),
        None,
    );
    process.expect_status("User config");
    process.expect_status("Ready");
    process.expect_body("original", support::timeout());
    process.send(b"\x06oriX\x04g");
    process.expect(">Find: orig");
    process.send(b"\x1b[23~");
    process.send(b"X");
    process.expect_body("Xoriginal", support::timeout());
    process.send(b"\x1b[21~");
    process.expect(">Find: orig");
    process.send(b"\x1b");
    process.expect_absent("Find: orig");
    process.send(b"\x1b[1;3C\x1b[24~R");
    process.expect_body("XoRiginal", support::timeout());
    process.send(b"\x13");
    assert_eq!(std::fs::read(&source).unwrap(), b"original");
    process.send(b"\x1b[20~");
    process.expect_status("Saved");
    assert_eq!(std::fs::read(&source).unwrap(), b"XoRiginal");
    process.send(b"Y\x11\x02");
    process.expect("Save your changes before continuing?");
    process.send(b"\x1b[Z\r");
    assert!(process.wait().success());
    process.assert_restored();
    assert_eq!(std::fs::read(source).unwrap(), b"XoRiginal");
}

/// K01/K06: an invalid reload retains the last map, and a bad startup stays recoverable.
#[test]
fn invalid_general_config_preserves_previous_revision_and_default_quit() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("ede");
    std::fs::create_dir(&root).unwrap();
    let config = root.join("config.toml");
    std::fs::write(&config, "[keybindings.global]\nquit = ['Ctrl+B']").unwrap();
    let source = directory.path().join("untouched.txt");
    std::fs::write(&source, "original").unwrap();
    let start = || {
        PtyChild::editor_with_options(
            Some("xterm-256color"),
            [&source],
            None,
            Some(directory.path()),
            None,
        )
    };
    let mut running = start();
    running.expect_status("User config");
    running.expect_status("Ready");
    std::fs::write(&config, "[keybindings.global]\nquit = ['Cmd+Q']").unwrap();
    run_action(&mut running, "Settings", 1);
    running.expect_status("Settings error");
    running.resize(20, 4);
    running.expect("Ctrl+B Quit");
    running.send(b"\x02");
    assert!(running.wait().success());
    running.assert_restored();

    let mut fallback = start();
    fallback.expect_status("Settings error");
    fallback.expect_status("Ready");
    run_action(&mut fallback, "Settings", 3); // Pause mouse capture.
    fallback.send(b"X");
    fallback.expect_body("Xoriginal", support::timeout());
    fallback.send(b"\x11");
    fallback.expect("Save your changes before continuing?");
    fallback.send(b"\x1b[Z\r");
    assert!(fallback.wait().success());
    fallback.assert_restored();
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        "[keybindings.global]\nquit = ['Cmd+Q']"
    );
    assert_eq!(std::fs::read_to_string(source).unwrap(), "original");
}

/// K07: an offscreen byte limit applies to the exact text and a reload rechecks eligibility.
#[test]
fn general_highlighting_limits_recheck_offscreen_crlf_lines() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("ede");
    std::fs::create_dir(&root).unwrap();
    let config = root.join("config.toml");
    let source = directory.path().join("limits.rs");
    let content = format!(
        "fn example() {{}}\r\n{}{}\r\n",
        "\r\n".repeat(40),
        "x".repeat(32)
    );
    std::fs::write(&source, format!("\u{feff}{content}")).unwrap();
    let write_limits = |line, document| {
        std::fs::write(
            &config,
            format!("[highlighting]\nmax_line_bytes = {line}\nmax_document_bytes = {document}\n"),
        )
        .unwrap();
    };
    write_limits(31, content.len());
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [&source],
        None,
        Some(directory.path()),
        None,
    );
    process.expect_status("Plain syntax");
    write_limits(32, content.len());
    run_action(&mut process, "Settings", 1);
    syntax_color(&mut process, 2, 0, vt100::Color::Idx(14));
    write_limits(0, content.len());
    run_action(&mut process, "Settings", 1);
    process.expect_status("Settings error");
    syntax_color(&mut process, 2, 0, vt100::Color::Idx(14));
    std::fs::write(
        root.join("highlighting.toml"),
        "default_theme = 'Aqua'\n[themes.Aqua]\nbase = 'dark'\n[themes.Aqua.colors]\nkeyword = '#1188DD'\n",
    ).unwrap();
    run_action(&mut process, "Highlighting", 2);
    syntax_color(&mut process, 2, 0, vt100::Color::Rgb(0x11, 0x88, 0xdd));
    process.expect_status("Settings error");
    write_limits(32, content.len() - 1);
    run_action(&mut process, "Settings", 1);
    process.expect_status("Plain syntax");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// K04/K05: edit a scalar with the keyboard at the minimum size and persist it.
#[test]
fn settings_keyboard_save_round_trips_at_minimum_size() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("ede");
    std::fs::create_dir(&root).unwrap();
    let config = root.join("config.toml");
    std::fs::write(
        &config,
        "# Keep this comment\n[keybindings.global]\nsettings = ['F9'] # keyboard opener\n",
    )
    .unwrap();
    let start = || {
        PtyChild::editor_with_options(
            Some("xterm-256color"),
            std::iter::empty::<&str>(),
            None,
            Some(directory.path()),
            None,
        )
    };
    let mut process = start();
    process.expect_status("User config");
    process.resize(40, 8);
    process.send(b"\x1b[20~");
    process.expect("Show line numbers");
    show_recovery(&mut process, "[Rec]");
    process.expect("Checkpoint interval (s) 5");
    process.send(b"\r");
    process.expect("Range 1–3600");
    process.send(b"\x7f2\r");
    process.expect("Checkpoint interval (s) 2");
    process.send(b"\t\r");
    process.expect_status("Settings saved");
    process.send(b"\x1b");
    process.expect_absent("Checkpoint interval");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();

    let output = std::fs::read_to_string(&config).unwrap();
    assert!(output.contains("checkpoint_interval_seconds = 2"));
    assert!(output.contains("# Keep this comment"));
    assert!(output.contains("settings = ['F9'] # keyboard opener"));
    let mut restarted = start();
    restarted.expect_status("User config");
    restarted.send(b"\x1b[20~");
    restarted.expect("Show line numbers");
    show_recovery(&mut restarted, "[Recovery]");
    restarted.expect("Checkpoint interval (s) 2");
    restarted.click_label("Restore Defaults", 1);
    restarted.expect("Checkpoint interval (s) 5");
    assert!(
        std::fs::read_to_string(&config)
            .unwrap()
            .contains("checkpoint_interval_seconds = 2")
    );
    restarted.send(b"\t\r");
    restarted.expect_status("Settings saved");
    restarted.send(b"\x1b");
    restarted.expect_absent("Checkpoint interval");
    restarted.send(b"\x11");
    assert!(restarted.wait().success());
    restarted.assert_restored();
    let output = std::fs::read_to_string(&config).unwrap();
    assert!(!output.contains("checkpoint_interval_seconds ="));
    assert!(!output.contains("settings ="));
    assert!(output.contains("# keyboard opener"));
}

/// K04: mouse entry, captured Enter, resize/cancel, typed replacement and discard protection.
#[test]
fn settings_capture_and_dirty_confirmation_at_minimum_size() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("ede");
    std::fs::create_dir(&root).unwrap();
    let config = root.join("config.toml");
    let original = "[keybindings.global]\nsettings = ['F9']\n";
    std::fs::write(&config, original).unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        None,
        Some(directory.path()),
        None,
    );
    process.expect_status("User config");
    process.expect_status("No open tabs");
    process.resize(40, 8);
    process.send(b"\x1b[20~");
    process.expect("Show line numbers");
    process.click_label("›", 5);
    process.expect(">SSH<");
    process.click_label_until("[Keys]", "App commands");
    process.send(b"\t\x1b[C\x1b[C\x1b[B");
    process.click_label("Activate button", 1);
    process.expect("1/1 Enter (Default)");
    process.click_label("[Replace]", 1);
    process.expect("Type the replacement shortcut");
    process.click_label("[Capture]", 1);
    process.expect("Press a shortcut to preview");
    process.send(b"\r\r\r");
    process.expect("Captured shortcut");
    process.expect(">Discard<");
    process.send(b"\x1b");
    process.expect("Type the replacement shortcut");
    process.click_label("[Capture]", 1);
    process.expect("Press a shortcut to preview");
    process.resize(20, 4);
    process.expect("Escape exit capture");
    process.send(b"\x1b");
    process.expect_absent("exit capture");
    process.resize(40, 8);
    process.expect("Type the replacement shortcut");
    process.send(b"\x7f\x7f\x7f\x7f\x7f\x1b[200~F10\x1b[201~\r");
    process.expect("1/1 F10 (Custom)");
    process.send(b"\x1b");
    process.expect("Activate button");
    process.send(b"\x1b");
    process.expect(">Keep Editing<");
    process.resize(20, 4);
    process.expect("Escape Cancel");
    process.resize(40, 8);
    process.expect(">Keep Editing<");
    process.send(b"\r");
    process.expect("Activate button");
    process.send(b"\x1b");
    process.expect(">Keep Editing<");
    process.send(b"\t\t\r");
    process.expect_absent("Keep Editing");
    assert_eq!(std::fs::read_to_string(config).unwrap(), original);
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

impl PtyChild {
    /// Close the terminal, as when its window is closed.
    fn close_terminal(&mut self) {
        self.master = File::open("/dev/null").unwrap();
    }
}

impl Drop for PtyChild {
    /// Terminate the owned child and its jobs, then give it a bounded chance to reap.
    ///
    /// The wrapper leads its own session and process group. The terminal's
    /// foreground group is the job it runs (an editor a shell started in its
    /// own group, or the wrapper's own group), and a background job of a
    /// shell without job control stays in the wrapper's group, so both groups
    /// are signalled to end an editor a failed test left running, even after
    /// the wrapper itself has exited.
    fn drop(&mut self) {
        // Read the foreground group first, while the session most likely
        // still owns the terminal. Darwin reports 0 for a terminal with no
        // foreground group, and killpg(0) would signal this test process's
        // own group.
        let foreground = nix::unistd::tcgetpgrp(&self.master)
            .ok()
            .filter(|group| group.as_raw() > 1 && *group != nix::unistd::getpgrp());
        // The wrapper's group is signalled before anything here reaps the
        // wrapper. While the wrapper is unreaped (running or a zombie), its
        // id names only its own group. Once reaped (by the test's `wait`),
        // the id stays reserved as long as any member of the group lives, so
        // the signal still reaches only that group; with no member left it
        // fails with ESRCH, unless in that gap an unrelated process both
        // took the id and made itself a group leader with it.
        if let Ok(pid) = i32::try_from(self.child.id()) {
            let _ = nix::sys::signal::killpg(Pid::from_raw(pid), Signal::SIGKILL);
        }
        if let Some(foreground) = foreground {
            let _ = nix::sys::signal::killpg(foreground, Signal::SIGKILL);
        }
        // Signal the wrapper's own id only while it is unreaped: a reaped
        // process id may already belong to an unrelated process.
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
        }
        // A killed Darwin session leader can remain in tty revocation until
        // this fixture's slave handle closes. Never block a failed test here.
        let deadline = Instant::now() + Duration::from_millis(150);
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
    }
}

/// The harness: dropping a `PtyChild` ends the job in the terminal's
/// foreground, even one a job-control shell started in its own process
/// group that ignores the hangup, so a failed test leaves no editor running.
#[test]
fn dropping_a_pty_child_ends_its_foreground_job() {
    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        "set -m; sh -c 'trap \"\" HUP; echo \"job $$ ready\"; exec sleep 300'; :",
    ]);
    let mut process = PtyChild::spawn(command);
    process.expect(" ready");
    let screen = process.parser.screen().contents();
    let pid: i32 = screen
        .split_whitespace()
        .skip_while(|word| *word != "job")
        .nth(1)
        .and_then(|word| word.parse().ok())
        .unwrap_or_else(|| panic!("no job pid in {screen:?}"));
    let job = Pid::from_raw(pid);
    assert_ne!(
        nix::unistd::getpgid(Some(job)).unwrap(),
        Pid::from_raw(i32::try_from(process.child.id()).unwrap()),
        "the job should run in its own process group"
    );
    drop(process);
    let deadline = support::deadline();
    // The job is not this process's child, so it vanishes once killed and
    // reaped by init; until then signal 0 still reaches it.
    while nix::sys::signal::kill(job, None).is_ok() {
        assert!(Instant::now() < deadline, "the foreground job survived");
        thread::sleep(Duration::from_millis(5));
    }
}

/// The harness: dropping a `PtyChild` whose wrapper has already exited, and
/// been reaped by the test or left a zombie, still ends a job that the
/// wrapper started in its own process group and that ignores the hangup.
#[test]
fn dropping_a_pty_child_ends_its_group_after_the_wrapper_exits() {
    for reap in [true, false] {
        let mut command = Command::new("/bin/sh");
        // The ignored hangup is inherited by the job, which stays in the
        // wrapper's group; the wrapper exits once the test has the job's pid.
        command.args([
            "-c",
            "trap '' HUP; sleep 300 & echo \"job $! ready\"; read -r _",
        ]);
        let mut process = PtyChild::spawn(command);
        process.expect(" ready");
        let screen = process.parser.screen().contents();
        let pid: i32 = screen
            .split_whitespace()
            .skip_while(|word| *word != "job")
            .nth(1)
            .and_then(|word| word.parse().ok())
            .unwrap_or_else(|| panic!("no job pid in {screen:?}"));
        let job = Pid::from_raw(pid);
        process.send(b"\n");
        let wrapper = Pid::from_raw(i32::try_from(process.child.id()).unwrap());
        assert_eq!(
            nix::unistd::getpgid(Some(job)).unwrap(),
            wrapper,
            "the job should run in the wrapper's process group"
        );
        // Wait for the wrapper to exit: reaped, as a test's `wait` does, or
        // left a zombie for the drop to find. Keep reading the terminal: on
        // macOS the last close of the terminal waits for its echoed output
        // to be read, so the wrapper cannot finish exiting until then.
        let deadline = support::deadline();
        loop {
            process.drain();
            let exited = if reap {
                process.child.try_wait().unwrap().is_some()
            } else {
                exited_unreaped(wrapper)
            };
            if exited {
                break;
            }
            assert!(Instant::now() < deadline, "the wrapper did not exit");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            nix::sys::signal::kill(job, None).is_ok(),
            "the job should outlive its wrapper"
        );
        drop(process);
        // The job is not this process's child, so it vanishes once killed
        // and reaped by init; until then signal 0 still reaches it.
        let deadline = support::deadline();
        while nix::sys::signal::kill(job, None).is_ok() {
            assert!(
                Instant::now() < deadline,
                "the job survived (wrapper reaped: {reap})"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Whether `pid`, a child of this process, has exited, leaving it unreaped
/// (`WNOWAIT`), so its process and group ids stay reserved.
fn exited_unreaped(pid: Pid) -> bool {
    // SAFETY: siginfo_t is plain old data for which all-zero bytes are valid.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: info is a valid, writable siginfo_t; waitid only fills it.
    let result = unsafe {
        libc::waitid(
            libc::P_PID,
            libc::id_t::try_from(pid.as_raw()).unwrap(),
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    assert_eq!(result, 0, "waitid: {}", io::Error::last_os_error());
    // With WNOHANG and no state change, waitid leaves si_pid zero.
    // SAFETY: waitid filled info for a child state change, or left it zeroed.
    let reported = unsafe { info.si_pid() };
    reported == pid.as_raw()
}

/// Ctrl+S cannot freeze output, Ctrl+C is copy, and pasted control bytes never become commands.
#[test]
fn real_shortcuts_paste_and_cleanup() {
    let mut process = PtyChild::editor();
    process.expect("Ready");
    assert!(
        !termios::tcgetattr(&process.slave)
            .unwrap()
            .input_flags
            .contains(InputFlags::IXON)
    );
    process.send(b"\x13");
    process.expect("Save As (new path)");
    process.send(b"\x1b");
    process.expect_absent("Save As (new path)");
    process.send(b"\x03");
    process.expect_status("No selection");
    process.send(b"\x1b[200~\x11\x13secret\x1b[201~");
    process.expect("secret");
    process.expect("<U+0011>");
    assert!(process.child.try_wait().unwrap().is_none());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Workspace controls have distinct colors, one-cell noninteractive gaps, and visible keyboard focus.
///
/// The session button shows the session's name, truncated at 40×8 so the tab
/// strip keeps room for the active tab and its close target.
#[test]
fn workspace_header_buttons_are_spaced_colored_and_reachable() {
    let root = tempfile::tempdir().unwrap();
    let path = root
        .path()
        .join("a long heading for an active workspace tab.txt");
    std::fs::write(&path, "body").unwrap();
    for (width, height, session) in [(80, 24, "[Session 1]"), (40, 8, "[Sess…]")] {
        let header = format!("{session} [Tabs] [Menu] [Quit]");
        let cells = header.chars().count() as u16;
        // Column of a label within the header, counted in terminal cells.
        let column = |label: &str| header[..header.find(label).unwrap()].chars().count() as u16;
        let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
        process.expect_status("Ready");
        if width != 80 {
            process.resize(width, height);
            process.expect_status("Ready");
        }
        process.expect(&header);
        let start = width - cells;
        let row = process.parser.screen().rows(0, width).next().unwrap();
        let Some(strip) = row.strip_suffix(header.as_str()) else {
            panic!("missing right-aligned header at {width} columns: {row}");
        };
        assert!(
            strip.contains('×'),
            "active tab lost its close button: {row}"
        );
        assert!(
            strip.chars().count() >= 12,
            "tab strip lost its minimum width: {row}"
        );
        // The active heading starts after its left divider.
        assert_eq!(process.parser.screen().cell(0, 0).unwrap().contents(), "│");
        assert!(process.parser.screen().cell(0, 1).unwrap().inverse());
        for (label, color) in [(session, 166), ("[Tabs]", 32), ("[Menu]", 5), ("[Quit]", 1)] {
            let x = start + column(label);
            assert_eq!(
                process.parser.screen().cell(0, x).unwrap().fgcolor(),
                vt100::Color::Idx(color),
                "{label} at {width} columns"
            );
        }
        let focused = format!(">{}<", &session[1..session.len() - 1]);
        let chars: Vec<char> = header.chars().collect();
        for (offset, character) in chars.iter().enumerate() {
            // Only the cells between two buttons are gaps; a name may contain spaces.
            if *character == ' ' && chars[offset - 1] == ']' && chars[offset + 1] == '[' {
                let column = usize::from(start) + offset + 1;
                process.send(format!("\x1b[<0;{column};1M\x1b[<0;{column};1m").as_bytes());
                process.send(b"\x1b[17~"); // F6 moves focus from the editor to the session button.
                process.expect(&focused);
                let focus = process.parser.screen().cell(0, start).unwrap();
                // Focus is bold reverse video in the terminal's own colors.
                assert!(focus.bold() && focus.inverse());
                assert_eq!(focus.fgcolor(), vt100::Color::Default);
                process.send(b"\x1b[Z"); // Shift+Tab returns focus to the editor.
                process.expect_absent(&focused);
            }
        }
        process.click_label(session, 1);
        process.expect("┌ Sessions");
        // Close Session shrinks to Close when it does not fit beside Back.
        process.expect(if width == 80 {
            "[Close Session]"
        } else {
            "[Close]"
        });
        process.click_label("[Back]", 1);
        process.expect_absent("┌ Sessions");
        process.click_label("[Tabs]", 1);
        process.expect("┌ Tabs ");
        process.send(b"\x1b");
        process.click_label("[Menu]", 1);
        process.expect("Actions (wheel/arrows)");
        process.send(b"\x1b[F\x1b[C\r"); // Last category, first command.
        process.expect("scroll help");
        process.send(b"\x1b");
        process.expect_absent("scroll help");
        process.send(b"\x1bOP"); // F1.
        process.expect("scroll help");
        process.send(b"\x1b");
        process.expect(">Menu<");
        process.send(b"\t");
        // Help's own Quit can still be present in a partially drawn frame.
        process.expect(&format!(
            "{}>Quit<",
            &header[..header.find("[Quit]").unwrap()]
        ));
        let column = usize::from(start + column("[Quit]")) + 1;
        process.send(format!("\x1b[<0;{column};1M\x1b[<0;{column};1m").as_bytes());
        assert!(process.wait().success());
        process.assert_restored();
    }
}

/// Resizing cancels a held header press even if it is released on the same control.
#[test]
fn workspace_header_rejects_stale_release_after_resize() {
    let mut process = PtyChild::editor();
    process.expect_status("Ready");
    let (_, menu) = process.label_position("[Menu]");
    process.send(format!("\x1b[<0;{menu};1M").as_bytes());
    process.expect(">Menu<");
    process.resize(40, 8);
    let (_, menu) = process.label_position(">Menu<");
    process.send(format!("\x1b[<0;{menu};1m").as_bytes());
    // F5 opens Settings from the workspace. An open Actions pane consumes it.
    process.send(b"\x1b[15~");
    process.expect("Show line numbers");
    process.send(b"\x1b");
    process.expect(">Menu<");
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// At 40×8, Tab Details survives resize and Close Selected Tab protects dirty text.
#[test]
fn compact_tab_details_and_guarded_close_survive_resize() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("original.txt");
    std::fs::write(&file, "original").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&file));
    process.expect_status("Ready");
    process.resize(40, 8);
    process.send(b"edited ");
    process.expect_body("edited original", support::timeout());
    process.click_label("[Tabs]", 1);
    process.click_label("[Details]", 1);
    process.expect("Tab Details");
    process.resize(80, 24);
    process.expect("Line ending");
    process.resize(40, 8);
    process.expect("Tab Details");
    process.send(b"\x1b");
    process.expect(">Details<");
    // `>Details<` is still drawn beside Tab Details; wait for it to close.
    process.expect_absent("Tab Details");
    process.click_label("[Close]", 1);
    process.expect("Unsaved changes");
    process.expect(">Cancel<");
    process.send(b"\r");
    process.expect("┌ Tabs ");
    process.click_label(" original.txt", 2);
    process.expect_body("edited original", support::timeout());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "original");
    process.send(b"\x13");
    process.expect_status("Saved");
    assert_eq!(std::fs::read_to_string(file).unwrap(), "edited original");
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// Help is modal and mouse transitions use the rendered target rectangles after resize.
#[test]
fn real_mouse_overlay_and_resize() {
    let mut process = PtyChild::editor();
    process.expect("Ready");
    let header = process.parser.screen().rows(0, ALL_COLUMNS).next().unwrap();
    let quit = header.rfind("[Quit]").unwrap();
    let column = unicode_width::UnicodeWidthStr::width(&header[..quit]) + 1;
    process.reset_output();
    process.send(b"\x1bOP");
    process.expect("Cmd aliases require");
    // Header Quit is underneath the overlay and must not be activated.
    process.send(format!("\x1b[<0;{column};1M\x1b[<0;{column};1m").as_bytes());
    process.expect_absent("Cmd aliases require");
    assert!(process.child.try_wait().unwrap().is_none());
    process.send(b"\x1bOP");
    process.expect("Cmd aliases require");
    assert!(process.child.try_wait().unwrap().is_none());
    process.reset_output();
    process.resize(20, 4);
    process.expect("Resize");
    process.reset_output();
    process.resize(80, 24);
    process.expect("Cmd aliases require");
    process.send(b"\x1b");
    process.click_label("[Quit]", 1);
    assert!(process.wait().success());
    process.assert_restored();
}

/// External termination remains distinct from Ctrl+C, restores all modes, and reports its signal.
#[test]
fn external_signals_restore_terminal() {
    for signal in [Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP] {
        let mut process = PtyChild::editor();
        process.expect("Ready");
        kill(process.editor_pid(), signal).unwrap();
        assert_eq!(process.wait().code(), Some(128 + signal as i32));
        process.assert_restored();
    }
}

/// Startup rejects unusable TERM before terminal mutation even with actual TTY descriptors.
#[test]
fn unusable_term_is_a_plain_error() {
    for term in [None, Some("dumb"), Some("")] {
        let mut process = PtyChild::editor_with_term(term);
        assert_eq!(process.wait().code(), Some(1));
        assert!(!process.output.contains(&0x1b));
        assert_eq!(process.restored.as_ref().unwrap(), &process.original);
    }
}

/// The descriptor limit an editor under test starts with.
enum DescriptorLimit {
    /// Only the soft limit, which the editor can raise.
    Soft(u16),
    /// The soft and the hard limit.
    Hard(u16),
}

impl PtyChild {
    /// Override TERM after the harness sets up TTY handles, testing the actual child environment.
    fn editor_with_term(term: Option<&str>) -> Self {
        Self::editor_with_path(term, None)
    }
    /// Supply an optional OS-native path through positional shell arguments, without interpolation.
    fn editor_with_path(term: Option<&str>, path: Option<&std::path::Path>) -> Self {
        Self::editor_with_args(term, path)
    }

    /// Supply the original native arguments to the executable under job control.
    fn editor_with_args(
        term: Option<&str>,
        args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
    ) -> Self {
        Self::editor_with_state(term, args, None)
    }

    /// Share only the selected recovery profile across otherwise independent processes.
    fn editor_with_state(
        term: Option<&str>,
        args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
        state: Option<&std::path::Path>,
    ) -> Self {
        Self::editor_with_options(term, args, state, None, None)
    }

    /// Start the editor with isolated state, highlighting configuration and an optional
    /// descriptor limit.
    fn editor_with_options(
        term: Option<&str>,
        args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
        state: Option<&std::path::Path>,
        config: Option<&std::path::Path>,
        descriptor_limit: Option<DescriptorLimit>,
    ) -> Self {
        let editor = env!("CARGO_BIN_EXE_ede").as_ref();
        Self::other_editor(editor, term, args, state, config, descriptor_limit)
    }

    /// Start `editor`, which may be another build of ede, in the same way.
    fn other_editor(
        editor: &std::ffi::OsStr,
        term: Option<&str>,
        args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
        state: Option<&std::path::Path>,
        config: Option<&std::path::Path>,
        descriptor_limit: Option<DescriptorLimit>,
    ) -> Self {
        // The interactive parent supplies job control and stays alive after ede exits,
        // allowing exact post-exit termios capture before Darwin revokes the slave PTY.
        let mut command = Command::new("/bin/sh");
        let script = r#"
if [ "$1" = unset ]; then unset TERM; else TERM=$2; export TERM; fi
if [ -n "$3" ]; then ulimit "$3" "$4" || exit 1; shift; fi
shift 3
# The nested shell expands its own PID and positional parameters.
# shellcheck disable=SC2016
/bin/sh -c 'printf "EDE_PID:%s\n" "$$"; program=$1; shift; exec "$program" "$@"' ede-child "$@"
result=$?
printf '\nEDE_EXIT:%s\n' "$result"
read -r _completion
exit "$result"
"#;
        let script = if std::env::var_os("EDE_BENCH_PEAK_RSS").is_some() {
            script.replacen(
                "\n/bin/sh -c",
                if cfg!(target_os = "macos") {
                    "\n/usr/bin/time -l /bin/sh -c"
                } else {
                    "\n/usr/bin/time -v /bin/sh -c"
                },
                1,
            )
        } else {
            script.into()
        };
        // `ulimit -n` lowers the soft and the hard limit together.
        let descriptor_limit = descriptor_limit.map(|limit| match limit {
            DescriptorLimit::Soft(limit) => ["-Sn".into(), limit.to_string()],
            DescriptorLimit::Hard(limit) => ["-n".into(), limit.to_string()],
        });
        command.args([
            "-i",
            "-c",
            script.as_str(),
            "ede-term-test",
            if term.is_none() { "unset" } else { "set" },
            term.unwrap_or(""),
        ]);
        match descriptor_limit {
            Some(limit) => command.args(limit),
            None => command.arg(""),
        };
        command.arg(editor);
        command.args(args);
        if let Some(state) = state {
            command.env("EDE_STATE_DIR", state);
        }
        let config_root = tempfile::tempdir().unwrap();
        command.env("XDG_CONFIG_HOME", config.unwrap_or(config_root.path()));
        let mut child = Self::spawn(command);
        child.keep_alive = true;
        child
    }
}

/// R01: Quit retains scratch text without asking for a filename or discard decision.
#[test]
fn scratch_quit_and_relaunch_retains_text_without_save_prompts() {
    let state = tempfile::tempdir().unwrap();
    let profile = state.path().join("state");
    let mut first = PtyChild::editor_with_state(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        Some(&profile),
    );
    first.new_scratch();
    first.send("retained scratch 界e\u{301}".as_bytes());
    first.expect_body("retained scratch", support::timeout());
    first.send(b"\x11");
    assert!(first.wait().success());
    first.assert_restored();
    let mut second = PtyChild::editor_with_state(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        Some(&profile),
    );
    second.expect_body("retained scratch 界e\u{301}", support::timeout());
    second.send(b"\x1a");
    second.expect_body("retained scratch 界e\u{301}", support::timeout());
    second.send(b"\x11");
    assert!(second.wait().success());
    second.assert_restored();
}

/// Replacement revisions participate in normal-exit scratch retention.
#[test]
fn replaced_scratch_is_restored_after_normal_quit() {
    let state = tempfile::tempdir().unwrap();
    let profile = state.path().join("state");
    let mut first = PtyChild::editor_with_state(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        Some(&profile),
    );
    first.new_scratch();
    first.send(b"one two one\x08one\t1");
    first.click_label("[Replace All]", 1);
    first.expect("Replace all — confirm scope");
    first.send(b"\t\r");
    first.expect("2 occurrences processed");
    first.send(b"\x1b");
    first.expect_absent("Options");
    first.send(b"\x11");
    assert!(first.wait().success());
    first.assert_restored();
    let mut second = PtyChild::editor_with_state(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        Some(&profile),
    );
    second.expect_body("1 two 1", support::timeout());
    second.send(b"\x11");
    assert!(second.wait().success());
    second.assert_restored();
}

/// F8: Home and End in the Replace All confirmation go to its top and end;
/// a confirmation that fits never scrolls its first line away.
#[test]
fn replace_all_confirmation_home_and_end_keep_fitting_text() {
    let mut process = PtyChild::editor();
    process.send(b"one two one\x08one\t1");
    process.click_label("[Replace All]", 1);
    process.expect("Replace all — confirm scope");
    process.expect("Current tab");
    // Left and Right move the focus between the two buttons, a visible change
    // that does not scroll. Each key is followed by the opposite one, so the
    // focus marker flips only after the editor has read the key before it.
    process.send(b"\x1b[C");
    process.expect(">Cancel<");
    for (index, key) in [
        &b"\x1b[F"[..],
        b"\x1b[H",
        b"\x1bOF",
        b"\x1bOH",
        b"\x1b[1;5F",
    ]
    .into_iter()
    .enumerate()
    {
        process.send(key);
        if index % 2 == 0 {
            process.send(b"\x1b[D");
            process.expect(">Replace All<");
        } else {
            process.send(b"\x1b[C");
            process.expect(">Cancel<");
        }
        let screen = process.parser.screen().contents();
        assert!(
            screen.contains("Current tab"),
            "{key:?} scrolled the confirmation: {screen}"
        );
    }
    process.send(b"\x1b");
    process.expect_absent("confirm scope");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// F01: An external named-file save refreshes the displayed text without terminal input.
#[test]
fn clean_named_file_refreshes_without_user_input() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("refresh.txt");
    std::fs::write(&path, "original disk contents").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect_body("original disk contents", support::timeout());
    process.expect("Ready");
    std::fs::write(&path, "updated by another process").unwrap();
    process.expect_body("updated by another process", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// C1: A tab created in one window becomes visible to another in the same session.
#[test]
fn default_session_shares_membership_and_survives_independent_quit() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("state");
    let launch = || {
        PtyChild::editor_with_state(
            Some("xterm-256color"),
            std::iter::empty::<&str>(),
            Some(&profile),
        )
    };
    let mut first = launch();
    let mut second = launch();
    first.expect_status("No open tabs");
    second.expect_status("No open tabs");
    first.new_scratch();
    first.expect_active_tab("Untitled 1");
    second.expect("Untitled 1");
    second.send(b"\x1b[19~");
    second.expect_status("Ready");
    first.send(b"\x11");
    assert!(first.wait().success());
    first.assert_restored();

    second.send(b"\x11");
    assert!(second.wait().success());
    second.assert_restored();
    let mut reopened = launch();
    reopened.expect("Untitled 1");
    reopened.send(b"\x11");
    assert!(reopened.wait().success());
    reopened.assert_restored();
}

/// Wait until the tab strip shows the labels in this order.
#[track_caller]
fn expect_order<const N: usize>(process: &mut PtyChild, labels: [&str; N]) {
    let deadline = support::deadline();
    loop {
        process.drain();
        let screen = process.parser.screen();
        let strip = screen.rows(0, ALL_COLUMNS).next().unwrap();
        let places = labels.map(|label| strip.find(label));
        if places.iter().all(Option::is_some) && places.is_sorted() {
            return;
        }
        assert!(Instant::now() < deadline, "not {labels:?}: {strip}");
        thread::sleep(Duration::from_millis(2));
    }
}

/// Tab grouping stage 02, C14: **Pin / Unpin Tab** in the Actions menu puts the
/// active tab first in the strip, and it is first again after a relaunch.
#[test]
fn a_tab_pinned_from_the_menu_stays_first_after_relaunch() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let paths = ["alpha.txt", "beta.txt", "gamma.txt"].map(|name| {
        let path = root.path().join(name);
        std::fs::write(&path, format!("body of {name}")).unwrap();
        path
    });
    let mut first = PtyChild::editor_with_state(Some("xterm-256color"), &paths, Some(&state));
    first.expect_status("Ready");
    expect_order(&mut first, ["alpha.txt", "beta.txt", "gamma.txt"]);
    // The previous tab of the first one is the last one.
    first.send(b"\x1b[18~");
    first.expect_active_tab("gamma.txt");
    first.expect_status("Ready");
    first.send(b"\x1bOQ");
    first.click_label(" Tabs", 1);
    first.click_label("Pin / Unpin Tab", 1);
    first.expect_status("Pinned gamma.txt");
    expect_order(&mut first, ["gamma.txt", "alpha.txt", "beta.txt"]);
    first.expect_active_tab("gamma.txt");
    first.send(b"\x11");
    assert!(first.wait().success());
    first.assert_restored();

    let mut second =
        PtyChild::editor_with_state(Some("xterm-256color"), [] as [&str; 0], Some(&state));
    second.expect_status("No open tabs");
    second.choose_session("Session 1");
    second.expect("body of gamma.txt");
    expect_order(&mut second, ["gamma.txt", "alpha.txt", "beta.txt"]);
    second.send(b"\x11");
    assert!(second.wait().success());
    second.assert_restored();
}

/// Choose `command` in **Menu → Tabs**.
#[track_caller]
fn choose(process: &mut PtyChild, command: &str) {
    process.send(b"\x1bOQ");
    process.click_label(" Tabs", 1);
    process.click_label(command, 1);
}

/// Tab grouping stage 03, C12: two of four tabs are put in a new group through
/// the chooser and come first in the strip. **Close Tabs to the Right** from
/// the first of them closes only the other one. After a relaunch the group is
/// back with its tab, and so are both ungrouped tabs.
#[test]
fn a_group_made_from_the_menu_is_closed_beside_and_restored() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let paths = ["a.txt", "b.txt", "c.txt", "d.txt"].map(|name| {
        let path = root.path().join(name);
        std::fs::write(&path, format!("body of {name}")).unwrap();
        path
    });
    let mut first = PtyChild::editor_with_state(Some("xterm-256color"), &paths, Some(&state));
    first.expect_status("Ready");
    // The previous tab of the first one is the last one, and the same again
    // once that is in a group.
    first.send(b"\x1b[18~");
    first.expect_active_tab("d.txt");
    first.expect_status("Ready");
    choose(&mut first, "Add Tab to Group");
    first.expect("Add d.txt to a group");
    first.send(b"Docs\r");
    first.expect_status("Created Docs with d.txt");
    expect_order(&mut first, ["d.txt", "a.txt", "b.txt", "c.txt"]);
    first.send(b"\x1b[18~");
    first.expect_active_tab("c.txt");
    first.expect_status("Ready");
    choose(&mut first, "Add Tab to Group");
    first.expect("Add c.txt to a group");
    first.expect("1 tab");
    first.send(b"\r");
    first.expect_status("Added c.txt to Docs");
    expect_order(&mut first, ["d.txt", "c.txt", "a.txt", "b.txt"]);
    first.send(b"\x1b[18~");
    first.expect_active_tab("d.txt");
    choose(&mut first, "Close Tabs to the Right");
    first.expect_status("Closed 1 tab");
    first.expect_active_tab("d.txt");
    expect_order(&mut first, ["d.txt", "a.txt", "b.txt"]);
    let strip = |process: &PtyChild| {
        let screen = process.parser.screen();
        screen.rows(0, ALL_COLUMNS).next().unwrap()
    };
    assert!(!strip(&first).contains("c.txt"), "{}", strip(&first));
    first.send(b"\x11");
    assert!(first.wait().success());
    first.assert_restored();

    let mut second =
        PtyChild::editor_with_state(Some("xterm-256color"), [] as [&str; 0], Some(&state));
    second.expect_status("No open tabs");
    second.choose_session("Session 1");
    second.expect("body of d.txt");
    expect_order(&mut second, ["d.txt", "a.txt", "b.txt"]);
    assert!(!strip(&second).contains("c.txt"), "{}", strip(&second));
    second.send(b"\x1b[19~");
    second.expect_active_tab("a.txt");
    second.expect_status("Ready");
    choose(&mut second, "Add Tab to Group");
    second.expect("Add a.txt to a group");
    second.expect("Docs");
    second.expect("1 tab");
    second.send(b"\x1b");
    second.expect_absent("Add a.txt to a group");
    second.send(b"\x11");
    assert!(second.wait().success());
    second.assert_restored();
}

/// Tab grouping stage 05, C18: from the Tabs pane, a tab is pinned, two checked
/// tabs are put in a new group, and the group is renamed and closed from its
/// row. A relaunch has the pinned tab and the one that was left alone.
#[test]
fn the_tabs_pane_pins_groups_renames_and_closes() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let paths = ["a.txt", "b.txt", "c.txt", "d.txt"].map(|name| {
        let path = root.path().join(name);
        std::fs::write(&path, format!("body of {name}")).unwrap();
        path
    });
    let mut first = PtyChild::editor_with_state(Some("xterm-256color"), &paths, Some(&state));
    first.expect("body of a.txt");
    first.expect_status("Ready");
    // The other files load in the background and can still change the pane.
    first.expect("│d.txt ×│");
    first.expect_absent("…");
    first.click_label("[Tabs]", 1);
    first.expect(" a.txt · active ");
    first.click_row(" b.txt");
    first.expect(" Selected: b.txt ");
    first.click_label("[Pin]", 1);
    first.expect_status("Pinned b.txt");
    first.expect(" ▪ Pinned · 1 tab ");
    first.expect("   └─ b.txt ");

    first.click_label("[Multi Select: Off]", 1);
    first.expect(" Nothing selected ");
    first.click_row("[ ]  c.txt");
    first.expect("[x]  c.txt ");
    first.click_row("[ ]  a.txt");
    first.expect("[x]  a.txt · active ");
    first.expect(" Selected: 2 tabs ");
    first.click_label("[Add to Group]", 1);
    first.expect("Add 2 tabs to a group");
    first.send(b"Docs\r");
    first.expect_status("Created Docs with 2 tabs");
    first.expect("[x]   Docs  · 2 tabs ");
    first.expect("[x]    ├─ a.txt · active ");
    first.expect("[x]    └─ c.txt ");

    first.click_label("[Multi Select: On]", 1);
    first.click_row(" Docs ");
    first.expect(" Selected: group Docs · 2 tabs ");
    first.click_label("[Rename Group]", 1);
    first.expect("┌ Rename group ─");
    // The old name is selected, so typing replaces it.
    first.send(b"Notes\r");
    first.expect_status("Renamed Docs to Notes");
    first.expect(" Selected: group Notes · 2 tabs ");
    first.click_label("[Close Group]", 1);
    first.expect_absent("┌ Tabs ");
    first.expect_active_tab("d.txt");
    first.expect_body("body of d.txt", support::timeout());
    first.send(b"\x11");
    assert!(first.wait().success());
    first.assert_restored();

    let mut second =
        PtyChild::editor_with_state(Some("xterm-256color"), [] as [&str; 0], Some(&state));
    second.expect_status("No open tabs");
    second.choose_session("Session 1");
    second.expect("body of d.txt");
    // A tab that finishes loading changes the strip, which drops a click.
    second.expect("│▪b.txt║d.txt ×│");
    second.expect_status("Ready");
    second.click_label("[Tabs]", 1);
    second.expect(" 2 tabs│");
    second.expect("   └─ b.txt ");
    second.expect(" d.txt · active ");
    second.send(b"\x1b");
    second.expect_absent("┌ Tabs ");
    second.send(b"\x11");
    assert!(second.wait().success());
    second.assert_restored();
}

/// Tab grouping stage 06, C11: a group of two files moves from its row in the
/// Tabs pane to another session. That session has its chip and both tabs, now
/// and after a relaunch.
#[test]
fn a_group_moves_to_another_session() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let paths = ["a.txt", "b.txt", "c.txt"].map(|name| {
        let path = root.path().join(name);
        std::fs::write(&path, format!("body of {name}")).unwrap();
        path
    });
    let strip = " Docs ▸ │a.txt ×│b.txt ×│";
    let mut first = PtyChild::editor_with_state(Some("xterm-256color"), &paths, Some(&state));
    first.expect("body of a.txt");
    first.expect_status("Ready");
    // The other files load in the background and can still change the pane.
    first.expect("│c.txt ×│");
    first.expect_absent("…");
    first.click_label("[Tabs]", 1);
    first.click_label("[Multi Select: Off]", 1);
    first.expect(" Nothing selected ");
    first.click_row("[ ]  a.txt");
    first.expect("[x]  a.txt · active ");
    first.click_row("[ ]  b.txt");
    first.expect(" Selected: 2 tabs ");
    first.click_label("[Add to Group]", 1);
    first.expect("Add 2 tabs to a group");
    first.send(b"Docs\r");
    first.expect_status("Created Docs with 2 tabs");
    first.click_label("[Multi Select: On]", 1);
    first.click_row(" Docs ");
    first.expect(" Selected: group Docs · 2 tabs ");

    // Escape returns to the group's row.
    first.click_label("[Move to Session]", 1);
    first.expect("┌ Move group Docs · 2 tabs to session ─");
    first.expect("[Move Here]");
    first.send(b"\x1b");
    first.expect(" Selected: group Docs · 2 tabs ");
    first.click_label("[Move to Session]", 1);
    first.click_label("[Move Here]", 1);
    first.expect_status("Moved group Docs to default");
    first.expect_active_tab("c.txt");
    first.expect_body("body of c.txt", support::timeout());
    first.expect_absent("Docs ▸");
    first.expect_absent("a.txt");

    first.choose_session("default");
    first.expect(strip);
    first.click_label("b.txt", 1);
    first.expect_active_tab("b.txt");
    first.expect_body("body of b.txt", support::timeout());
    first.send(b"\x11");
    assert!(first.wait().success());
    first.assert_restored();

    let mut second =
        PtyChild::editor_with_state(Some("xterm-256color"), [] as [&str; 0], Some(&state));
    second.expect(strip);
    second.expect_body("body of ", support::timeout());
    second.choose_session("Session 1");
    second.expect_active_tab("c.txt");
    second.expect_absent("Docs ▸");
    second.send(b"\x11");
    assert!(second.wait().success());
    second.assert_restored();
}

/// Tab grouping stage 04, C15: a pinned heading stays while the wheel scrolls
/// the strip. A click on a group's chip collapses it and shows the next visible
/// tab, another one expands it beside the tab that is shown, and a group that
/// was left collapsed still is after a relaunch.
#[test]
fn a_chip_collapses_its_group_and_a_relaunch_keeps_it() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let names = [
        "pin.txt", "a.txt", "b.txt", "c1.txt", "c2.txt", "c3.txt", "c4.txt",
    ];
    let paths = names.map(|name| {
        let path = root.path().join(name);
        std::fs::write(&path, format!("body of {name}")).unwrap();
        path
    });
    let strip = |process: &PtyChild| {
        let screen = process.parser.screen();
        screen.rows(0, ALL_COLUMNS).next().unwrap()
    };
    let mut first = PtyChild::editor_with_state(Some("xterm-256color"), &paths, Some(&state));
    first.expect("body of pin.txt");
    first.expect_status("Ready");
    choose(&mut first, "Pin / Unpin Tab");
    first.expect_status("Pinned pin.txt");
    first.expect("│▪pin.txt║");
    for (name, keys, status) in [
        ("a.txt", "Docs\r", "Created Docs with a.txt"),
        ("b.txt", "\r", "Added b.txt to Docs"),
    ] {
        first.send(b"\x1b[19~");
        first.expect_active_tab(name);
        first.expect_status("Ready");
        choose(&mut first, "Add Tab to Group");
        first.expect(&format!("Add {name} to a group"));
        first.send(keys.as_bytes());
        first.expect_status(status);
    }
    first.expect(" Docs ▸ │a.txt ×│b.txt ×│");

    first.click_label(" Docs ▸ ", 1);
    first.expect(" Docs 2 ▾ │c1.txt ×│");
    first.expect_active_tab("c1.txt");
    first.expect_body("body of c1.txt", support::timeout());
    // What is typed in the same breath goes on in the tab that stays.
    let (row, column) = first.label_position(" Docs 2 ▾ ");
    let click = format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m");
    first.send(format!("{click}X").as_bytes());
    first.expect(" Docs ▸ │a.txt ×│b.txt ×│");
    first.expect_body("1 Xbody of c1.txt", support::timeout());
    first.send(b"\x1a");
    first.expect_body("1 body of c1.txt", support::timeout());

    // One notch hides the chip with its first tab, the next one the other tab.
    for (hidden, shown) in [("‹1│", "│b.txt ×│"), ("‹2│", "│c1.txt ×│")] {
        first.send(b"\x1b[<65;3;1M");
        first.expect(hidden);
        first.expect(shown);
        let strip = strip(&first);
        assert!(strip.starts_with("│▪pin.txt║"), "{strip}");
        assert!(!strip.contains("Docs"), "{strip}");
    }
    first.expect_active_tab("c1.txt");
    first.expect_body("body of c1.txt", support::timeout());
    for _ in 0..2 {
        first.send(b"\x1b[<64;3;1M");
    }
    first.click_label(" Docs ▸ ", 1);
    first.expect(" Docs 2 ▾ │");
    first.expect_active_tab("c1.txt");
    first.expect_status("Ready");
    first.send(b"\x11");
    assert!(first.wait().success());
    first.assert_restored();

    let mut second =
        PtyChild::editor_with_state(Some("xterm-256color"), [] as [&str; 0], Some(&state));
    second.expect_status("No open tabs");
    second.choose_session("Session 1");
    second.expect("body of c1.txt");
    second.expect("│▪pin.txt║");
    second.expect(" Docs 2 ▾ │c1.txt ×│");
    second.expect_active_tab("c1.txt");
    second.send(b"\x11");
    assert!(second.wait().success());
    second.assert_restored();
}

/// Tab grouping stage 07, C11: tabs are pinned and grouped from the menus of
/// their headings and a group is collapsed from the menu of its chip, all while
/// another tab stays active. Shift+F10 in the Tabs pane takes a tab out of the
/// collapsed group.
#[test]
fn context_menus_change_tabs_that_are_not_active() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let paths = ["a.txt", "b.txt", "c.txt", "d.txt"].map(|name| {
        let path = root.path().join(name);
        std::fs::write(&path, format!("body of {name}")).unwrap();
        path
    });
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), &paths, Some(&state));
    process.expect("body of a.txt");
    process.expect_status("Ready");
    // A tab that finishes loading changes the strip, which drops a click.
    process.expect("│a.txt ×│b.txt ×│c.txt ×│d.txt ×│");
    process.expect_absent("…");

    process.right_click_label("c.txt");
    process.expect("│ Close Tabs to the Right │");
    process.click_label(" Pin Tab ", 1);
    process.expect_status("Pinned c.txt");
    process.expect("│▪c.txt║a.txt ×│b.txt ×│d.txt ×│");
    process.expect_absent("Close Tabs to the Right");

    process.right_click_label("b.txt");
    process.click_label(" Add to Group… ", 1);
    process.expect("Add b.txt to a group");
    process.send(b"Docs\r");
    process.expect_status("Created Docs with b.txt");
    process.expect("║ Docs ▸ │b.txt ×│a.txt ×│d.txt ×│");
    process.right_click_label("d.txt");
    process.expect(" Close Tabs to the Left ");
    process.send(b"\x1b[B\r");
    process.expect("Add d.txt to a group");
    process.send(b"\r");
    process.expect_status("Added d.txt to Docs");
    process.expect("║ Docs ▸ │b.txt ×│d.txt ×│a.txt ×│");

    process.right_click_label(" Docs ▸ ");
    process.expect(" Collapse Group ");
    process.send(b"\r");
    process.expect("║ Docs 2 ▾ │a.txt ×│");
    process.expect_active_tab("a.txt");
    process.expect_body("body of a.txt", support::timeout());

    process.click_label("[Tabs]", 1);
    process.expect(" a.txt · active ");
    process.click_row(" b.txt");
    process.expect(" Selected: b.txt ");
    process.send(b"\x1b[21;2~");
    process.expect(" Add to Another Group… ");
    process.expect(" Remove from Group ");
    process.send(b"\x1b[B\r");
    process.expect_status("Removed b.txt from Docs");
    process.expect(" Selected: b.txt ");
    process.expect(" Docs  · 1 tab · collapsed ");
    process.send(b"\x1b");
    process.expect_absent("┌ Tabs ");
    process.expect("║ Docs 1 ▾ │b.txt ×│a.txt ×│");
    process.expect_active_tab("a.txt");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Stage 7 macOS F4: at 80×24, with a non-default session active, a mouse
/// click on **New** or **Rename** opens the name form rather than
/// dismissing the pane. Each click arrives as a terminal with any-motion
/// tracking sends it: motion onto the button, then press and release, with
/// a motion report between them at the same cell.
#[test]
fn sessions_new_and_rename_clicks_open_their_forms_at_80x24() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("state");
    let mut editor = PtyChild::editor_with_state(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        Some(&profile),
    );
    editor.expect_status("No open tabs");
    // Make "Planning" the active session.
    editor.open_sessions();
    editor.click_label("[New]", 1);
    editor.expect("New session");
    editor.send(b"Planning\r");
    editor.expect_absent("New session");
    // New attaches this window to the session. Wait for its button and for
    // the switch to finish: a click sent meanwhile is dropped as stale.
    editor.expect("Planning<");
    editor.expect_absent("| working");
    let native_click = |editor: &mut PtyChild, label: &str| {
        let (row, column) = editor.label_position(label);
        let click = format!(
            "\x1b[<35;{column};{row}M\x1b[<0;{column};{row}M\x1b[<32;{column};{row}M\x1b[<0;{column};{row}m"
        );
        editor.send(click.as_bytes());
    };
    for (button, form, prefilled) in [
        ("[Rename]", "Rename session", Some("Planning")),
        ("[New]", "New session", None),
    ] {
        editor.open_sessions();
        editor.expect("┌ Sessions");
        native_click(&mut editor, button);
        editor.expect(&format!("┌ {form}"));
        editor.expect("[OK]");
        if let Some(name) = prefilled {
            let screen = editor.parser.screen().contents();
            assert!(
                screen
                    .lines()
                    .any(|row| row.starts_with(&format!("    │{name} "))),
                "{screen}"
            );
        }
        // Escape leaves the form and the pane with it.
        editor.send(b"\x1b");
        editor.expect_absent(form);
        editor.expect_absent("┌ Sessions");
    }
    editor.send(b"\x11");
    assert!(editor.wait().success());
    editor.assert_restored();
}

/// Session naming, parking and reattachment use the same UI at the minimum size.
#[test]
fn sessions_pane_creates_renames_and_restores_parked_tabs() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("state");
    let launch = || {
        PtyChild::editor_with_state(
            Some("xterm-256color"),
            std::iter::empty::<&str>(),
            Some(&profile),
        )
    };
    let mut editor = launch();
    let mut peer = launch();
    peer.expect_status("No open tabs");
    peer.open_sessions();
    peer.expect("[Switch]");
    editor.expect_status("No open tabs");
    editor.resize(40, 8);
    editor.open_sessions();
    editor.click_label("[New]", 1);
    editor.expect("New session");
    editor.send(b"Planning\r");
    editor.expect_absent("New session");
    peer.expect("Planning");
    editor.new_scratch();
    editor.send(b"park me");
    editor.expect_body("park me", support::timeout());
    editor.choose_session("default");
    editor.expect_status("No open tabs");
    editor.open_sessions();
    editor.expect("┌ Sessions");
    editor.click_label("Planning", 1);
    editor.click_label("[Rename]", 1);
    editor.expect("Rename session");
    editor.send(b"\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\r");
    editor.expect_absent("Rename session");
    peer.expect("Session 1");
    peer.expect_absent("Planning");
    editor.open_sessions();
    editor.expect("┌ Sessions");
    editor.click_label("Session 1", 2);
    editor.expect_body("park me", support::timeout());
    editor.send(b"\x11");
    assert!(editor.wait().success());
    editor.assert_restored();
    peer.send(b"\x1b");
    peer.expect_absent("┌ Sessions");
    peer.click_label("[Quit]", 1);
    assert!(peer.wait().success());
    peer.assert_restored();
}

/// C3: A losing same-base checkpoint can be retained as a separate durable scratch.
#[test]
fn shared_scratch_checkpoints_preserve_winner_and_private_copy() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("state");
    let launch = || {
        PtyChild::editor_with_state(
            Some("xterm-256color"),
            std::iter::empty::<&str>(),
            Some(&profile),
        )
    };
    let mut seed = launch();
    seed.new_scratch();
    seed.send(b"base");
    seed.expect_body("base", support::timeout());
    seed.send(b"\x11");
    assert!(seed.wait().success());
    let mut winner = launch();
    let mut peer = launch();
    for editor in [&mut winner, &mut peer] {
        editor.expect_body("base", support::timeout());
        editor.expect_status("Ready");
    }
    winner.send(b"-winner");
    winner.expect_body("base-winner", support::timeout());
    peer.send(b"-private");
    peer.expect_body("base-private", support::timeout());
    winner.send(b"\x11");
    assert!(winner.wait().success());
    peer.send(b"\x11");
    peer.expect("Keep as Separate Scratch");
    peer.click_label("[Keep as Separate Scratch]", 1);
    peer.expect_body("base-private", support::timeout());
    peer.expect_status("Scratch checkpoint retained");
    peer.send(b"\x11");
    assert!(peer.wait().success());

    let mut reopened = launch();
    reopened.expect_body("base-private", support::timeout());
    reopened.send(b"\x1b[18~");
    reopened.expect_body("base-winner", support::timeout());
    reopened.send(b"\x11");
    assert!(reopened.wait().success());
}

/// C2: Two editors can save a shared path without losing either window's edits.
#[test]
fn named_save_conflict_preserves_disk_text_and_local_undo() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("state");
    let path = directory.path().join("report.txt");
    std::fs::write(&path, b"base").unwrap();
    let launch = || PtyChild::editor_with_state(Some("xterm-256color"), [&path], Some(&profile));
    let mut first = launch();
    let mut second = launch();
    for editor in [&mut first, &mut second] {
        editor.expect_body("base", support::timeout());
        editor.expect_status("Ready");
    }

    first.send(b"shared ");
    first.expect_body("shared base", support::timeout());
    first.send(b"\x13");
    first.expect_status("Saved");
    second.expect_body("shared base", support::timeout());

    first.send(b"first ");
    first.expect_body("shared first base", support::timeout());
    second.send(b"\x1b[200~second \x1b[201~");
    second.expect_body("second shared base", support::timeout());
    first.send(b"\x13");
    first.expect_status("Saved");
    second.send(b"\x13");
    second.expect("Keep Editing");
    second.expect("Open Saved Version");
    second.expect("report.txt changed on disk");
    assert_eq!(std::fs::read(&path).unwrap(), b"shared first base");
    second.click_label("[Open Saved Version]", 1);
    second.expect_body("shared first base", support::timeout());
    second.expect_status("Ready");
    // F4, Save As.
    second.send(b"\x1bOS");
    second.expect_status("Document is read-only");
    second.send(b"\x1b[18~");
    second.expect_body("second shared base", support::timeout());
    second.send(b"\x13");
    second.expect("Keep Editing");
    second.send(b"\x1b");
    second.expect_body("second shared base", support::timeout());
    second.send(b"\x1a");
    second.expect_body("shared first base", support::timeout());

    for editor in [&mut first, &mut second] {
        editor.send(b"\x11");
        assert!(editor.wait().success());
        editor.assert_restored();
    }
}

/// C2: Conflict Save As creates a separate path and reloads the original tab in place.
#[test]
fn named_conflict_save_as_keeps_original_and_attaches_copy() {
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("original.txt");
    let copy = directory.path().join("private-copy.txt");
    std::fs::write(&original, b"old").unwrap();
    let mut editor = PtyChild::editor_with_path(Some("xterm-256color"), Some(&original));
    editor.expect_status("Ready");
    editor.send(b"private ");
    editor.expect_body("private old", support::timeout());
    std::fs::write(&original, b"peer bytes").unwrap();
    editor.send(b"\x13");
    editor.click_label("[Save As]", 1);
    editor.expect("Save As (new path)");
    editor.send(copy.as_os_str().as_encoded_bytes());
    editor.send(b"\r");
    editor.expect_body("peer bytes", support::timeout());
    editor.expect_status("Copy saved; original reloaded");
    editor.expect("private-copy.txt");
    assert_eq!(std::fs::read(&original).unwrap(), b"peer bytes");
    assert_eq!(std::fs::read(&copy).unwrap(), b"private old");
    editor.send(b"\x1b[19~");
    editor.expect_body("private old", support::timeout());
    editor.expect_status("Ready");
    editor.send(b"\x11");
    assert!(editor.wait().success());
    editor.assert_restored();
}

/// A valid Linux XDG state root does not depend on HOME being set.
#[test]
#[cfg(target_os = "linux")]
fn xdg_state_root_works_without_home() {
    let directory = tempfile::tempdir().unwrap();
    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        "unset HOME EDE_STATE_DIR; exec \"$1\"",
        "ede-xdg",
        env!("CARGO_BIN_EXE_ede"),
    ]);
    command.env("XDG_STATE_HOME", directory.path());
    let mut process = PtyChild::spawn(command);
    process.new_scratch();
    process.send(b"\x11");
    assert!(process.wait().success());
    assert!(directory.path().join("ede/catalog").exists());
}

/// F01/F04: symlink retargets, rename saves and transient invalid sources preserve last-good text.
#[test]
fn refresh_recovers_after_missing_invalid_and_retargeted_sources() {
    use std::os::unix::fs::symlink;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("watched");
    std::fs::write(&path, "last good text").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect_body("last good text", support::timeout());
    process.expect_status("Ready");
    std::fs::remove_file(&path).unwrap();
    process.expect("File refresh unavailable");
    process.expect_body("last good text", support::timeout());
    std::fs::write(&path, b"\xffinvalid").unwrap();
    process.expect("File refresh failed");
    process.expect_body("last good text", support::timeout());
    let target = directory.path().join("target");
    std::fs::write(&target, "valid symlink target").unwrap();
    std::fs::remove_file(&path).unwrap();
    symlink(&target, &path).unwrap();
    process.expect_body("valid symlink target", support::timeout());
    let replacement = directory.path().join("replacement");
    std::fs::write(&replacement, "rename saved").unwrap();
    std::fs::rename(&replacement, &target).unwrap();
    process.expect_body("rename saved", support::timeout());
    process.send(b"local ");
    process.expect_body("local rename saved", support::timeout());
    std::fs::write(&target, "external while dirty").unwrap();
    process.expect("local edits preserved");
    process.expect_body("local rename saved", support::timeout());
    process.send(b"\x13");
    process.expect("work retained");
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "external while dirty"
    );
    process.send(b"\x1b");
    process.expect_absent("work retained");
    process.send(b"\x11");
    process.expect("Unsaved changes");
    process.send(b"\t\t\r");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Two windows add tabs to a session of 160, and each shows the other's.
#[test]
fn two_windows_add_tabs_to_a_session_that_has_many() {
    let _turn = large_session_turn();
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("state");
    let launch = || {
        PtyChild::editor_with_state(
            Some("xterm-256color"),
            std::iter::empty::<&str>(),
            Some(&profile),
        )
    };
    let mut first = launch();
    first.new_scratch();
    first.send(&[0x0e; 159]);
    first.expect_with_timeout("Untitled 160", Duration::from_secs(60));
    let mut peer = launch();
    peer.expect_status("Ready");
    peer.send(b"\x0e");
    peer.expect_active_tab("Untitled 161");
    peer.expect_status("Ready");
    first.expect("1›"); // One tab more after the active one.
    first.send(b"\x1b[19~"); // Next tab (F8).
    first.expect_active_tab("Untitled 161");
    first.send(b"\x0e");
    first.expect_active_tab("Untitled 162");
    peer.expect("1›");
    peer.send(b"\x1b[19~");
    peer.expect_active_tab("Untitled 162");
    for editor in [&mut first, &mut peer] {
        editor.send(b"\x11");
        assert!(editor.wait().success());
        editor.assert_restored();
    }
}

/// Stage 04, C11: with 2,000 tabs a name typed into the Tabs pane leaves the
/// tab that has it, and Enter shows that tab.
#[test]
fn a_typed_name_finds_one_of_thousands_of_tabs() {
    let _turn = large_session_turn();
    let directory = tempfile::tempdir().unwrap();
    let paths = numbered_files(directory.path(), "part", 2_000);
    let mut editor = PtyChild::editor_with_args(Some("xterm-256color"), &paths);
    editor.expect_body("body part-000", support::timeout());
    editor.click_label("[Tabs]", 1);
    editor.expect(" 2,000 tabs");
    editor.send(b"T-1729.");
    editor.expect(" 1 of 2,000 tabs");
    editor.expect("Selected: part-1729.txt");
    editor.send(b"\r");
    editor.expect_body("body part-1729", support::timeout());
    editor.expect_active_tab("part-1729.txt");
    editor.expect_absent("Selected: ");
    editor.send(b"\x11");
    assert!(editor.wait().success());
    editor.assert_restored();
}

/// C4: a visit to hundreds of thousands of tabs keeps the edits made on the
/// way, with no more files open than for a few tabs.
#[test]
fn edits_stay_on_a_visit_to_hundreds_of_tabs() {
    let _turn = large_session_turn();
    let directory = tempfile::tempdir().unwrap();
    let paths = numbered_files(directory.path(), "part", 2_000);
    let mut editor = PtyChild::editor_with_args(Some("xterm-256color"), &paths);
    editor.expect_body("body part-000", support::timeout());
    let edited = |index: &usize| index.is_multiple_of(10);
    for index in 0..200 {
        if index > 0 {
            editor.send(b"\x1b[19~"); // Next tab (F8).
            editor.expect_body(&format!("body part-{index:03}"), support::timeout());
        }
        if edited(&index) {
            editor.expect_status("Ready");
            editor.send(b"X");
            editor.expect_body(&format!("Xbody part-{index:03}"), support::timeout());
        }
        #[cfg(target_os = "linux")]
        {
            let open = open_descriptors(&editor);
            assert!(open < 100, "{open} descriptors are open at tab {index}");
        }
    }
    editor.send(b"\x11");
    for index in (0..200).filter(edited) {
        editor.expect("Unsaved changes");
        editor.expect(">Cancel<");
        editor.send(b"\t");
        editor.expect(">Save<");
        editor.send(b"\r");
        // After the last one ede ends at once.
        if index < 190 {
            editor.expect_status(&format!("part-{index:03}.txt — Saved"));
        }
    }
    assert!(editor.wait().success());
    editor.assert_restored();
    for (index, path) in paths.iter().enumerate() {
        let edit = if index < 200 && edited(&index) {
            "X"
        } else {
            ""
        };
        let text = std::fs::read_to_string(path).unwrap();
        assert_eq!(text, format!("{edit}body part-{index:03}\n"));
    }
}

/// Startup order, keyboard tab switching, and tab-local edit history reach the executable.
#[test]
fn startup_tabs_keep_independent_contents_and_history() {
    let directory = tempfile::tempdir().unwrap();
    let a = directory.path().join("alpha.txt");
    let b = directory.path().join("beta.txt");
    std::fs::write(&a, "alpha body").unwrap();
    std::fs::write(&b, "beta body").unwrap();
    let mut process = PtyChild::editor_with_args(Some("xterm-256color"), [&a, &b, &a]);
    process.expect_body("alpha body", support::timeout());
    process.expect_status("Ready");
    process.send("界\x1b[19~".as_bytes()); // Next tab (F8).
    process.expect_body("beta body", support::timeout());
    process.send(b"B\x1b[18~"); // Previous tab (F7).
    process.expect_body("界alpha body", support::timeout());
    process.send(b"\x1a\x1b[19~");
    process.expect_body("Bbeta body", support::timeout());
    process.send(b"\x13");
    process.expect_status("Saved");
    assert_eq!(std::fs::read_to_string(&a).unwrap(), "alpha body");
    assert_eq!(std::fs::read_to_string(&b).unwrap(), "Bbeta body");
    process.send(b"\x17");
    process.expect_body("alpha body", support::timeout());
    process.send(b"\x17");
    process.expect("No open tabs");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Cancelling quit on a later tab must retain every earlier unsaved buffer.
#[test]
fn cancel_quit_preserves_tabs_after_earlier_discard_choice() {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first.txt");
    let second = directory.path().join("second.txt");
    std::fs::write(&first, "").unwrap();
    std::fs::write(&second, "").unwrap();
    let mut process = PtyChild::editor_with_args(Some("xterm-256color"), [&first, &second]);
    process.expect_status("Ready");
    process.send(b"first-unsaved");
    process.expect_body("first-unsaved", support::timeout());
    process.send(b"\x1b[19~");
    process.expect_active_tab("second.txt");
    process.send(b"second-unsaved");
    process.expect_body("second-unsaved", support::timeout());
    process.send(b"\x11");
    process.expect_quit_confirmation("first.txt");
    process.send(b"\t\t\r");
    process.expect_quit_confirmation("second.txt");
    process.send(b"\r"); // Default Cancel.
    process.expect_absent("Unsaved changes");
    process.expect_body("second-unsaved", support::timeout());
    process.send(b"\x1b[18~");
    process.expect_body("first-unsaved", support::timeout());
    process.send(b"\x11");
    process.expect_quit_confirmation("first.txt");
    process.send(b"\t\t\r");
    process.expect_quit_confirmation("second.txt");
    process.send(b"\t\t\r");
    assert!(process.wait().success());
    process.assert_restored();
}

/// The picker navigates native entries and accepts a pasted relative path literally.
#[test]
fn picker_browses_directories_and_opens_literal_pasted_path() {
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("original.txt");
    let child = directory.path().join("child");
    std::fs::create_dir(&child).unwrap();
    std::fs::write(&original, "original body").unwrap();
    std::fs::write(child.join(".file with spaces"), "picked body").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&original));
    process.expect_status("Ready");
    process.send(b"\x0f");
    process.expect("Open file");
    process.expect("child/");
    process.send(b"\r");
    process.expect(".file with spaces");
    process.send(b"\t\x1b[200~.file with spaces\x1b[201~\r");
    process.expect_body("picked body", support::timeout());
    process.send(b"\x1b[18~");
    process.expect_body("original body", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Completion browses and selects a file without submitting it.
#[test]
fn picker_completes_a_path_and_previews_without_opening() {
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("original.txt");
    let child = directory.path().join("nested files");
    std::fs::create_dir(&child).unwrap();
    std::fs::write(&original, "original payload").unwrap();
    std::fs::write(child.join("report.txt"), "selected payload").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&original));
    process.expect_status("Ready");
    process.send(b"\x0f");
    process.expect("Open file");
    process.send(b"\x01nes\t");
    process.expect("report.txt");
    process.send(b"rep\t");
    process.expect("nested files/report.txt");
    process.expect_absent("selected payload");
    process.send(b"\r");
    process.expect_body("selected payload", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Follow previews a pasted file while the original tab remains active.
#[test]
fn follow_picker_corrects_a_component_and_submits_the_original_draft() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path();
    let original = base.join("original.txt");
    std::fs::write(&original, "original document").unwrap();
    std::fs::create_dir_all(base.join("a/b")).unwrap();
    std::fs::write(base.join("a/b/live file.log"), "live history").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&original));
    process.expect_status("Ready");
    run_action(&mut process, "Streams", 0);
    process.expect("Follow file");
    process.send(b"\t\x01a/bogus/live file.log");
    process.expect("bogus:");
    process.expect("Path a/bogus");
    let (row, col) = process
        .parser
        .screen()
        .rows(0, ALL_COLUMNS)
        .enumerate()
        .find_map(|(row, line)| {
            line.contains("Path a/bogus").then(|| {
                let start = line.find("bogus").unwrap();
                (
                    row as u16,
                    unicode_width::UnicodeWidthStr::width(&line[..start]) as u16,
                )
            })
        })
        .unwrap();
    for offset in 0..5 {
        screen_color(&mut process, row, col + offset, vt100::Color::Idx(1));
    }
    assert_ne!(
        process
            .parser
            .screen()
            .cell(row, col + 5)
            .unwrap()
            .fgcolor(),
        vt100::Color::Idx(1)
    );
    let (x, y) = (col + 2, row + 1);
    process.send(format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m").as_bytes());
    for _ in 0..4 {
        process.send(b"\x1b[3~");
    }
    process.expect("> live file.log");
    process.expect_absent("live history");
    process.send(b"\r");
    process.expect_body("live history", support::timeout());
    process.send(b"\x11");
    process.expect("discard retained stream history");
    process.send(b"\x1b[Z\r");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A typed destination can browse into an existing folder without saving there.
#[test]
fn save_picker_browses_before_committing_a_new_destination() {
    let directory = tempfile::tempdir().unwrap();
    let child = directory.path().join("new files");
    std::fs::create_dir(&child).unwrap();
    std::fs::write(child.join("visible.txt"), "neighbor").unwrap();
    let mut process = PtyChild::editor();
    process.expect_status("Ready");
    process.send(b"draft payload\x13");
    process.expect("Save As (new path)");
    process.send(b"\x1b[200~");
    process.send(child.as_os_str().as_encoded_bytes());
    process.send(b"\x1b[201~\r");
    process.expect("visible.txt");
    assert_eq!(std::fs::read_dir(&child).unwrap().count(), 1);
    process.send(b"draft.txt\r");
    process.expect_status("Saved");
    assert_eq!(
        std::fs::read(child.join("draft.txt")).unwrap(),
        b"draft payload"
    );
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A failed capture exports its committed prefix after explicit browsing and submission.
#[test]
fn export_picker_cancels_and_publishes_only_to_a_new_path() {
    let directory = tempfile::tempdir().unwrap();
    let destination = directory.path().join("retained.txt");
    let (mut process, mut writer) = piped_editor();
    let bytes = b"retained stream payload\n";
    writer.write_all(bytes).unwrap();
    process.expect_body("retained stream payload", support::timeout());
    writer.write_all(b"\xff").unwrap();
    process.expect_status("Incomplete capture");
    run_action(&mut process, "Streams", 6);
    process.expect("Export Retained Copy (new path)");
    process.expect("Only the committed prefix will be copied.");
    process.send(destination.as_os_str().as_encoded_bytes());
    process.send(b"\x1b");
    process.expect_absent("Export Retained Copy (new path)");
    assert!(!destination.exists());
    run_action(&mut process, "Streams", 6);
    process.expect("Export Retained Copy (new path)");
    process.send(b"\x1b[200~");
    process.send(destination.as_os_str().as_encoded_bytes());
    process.send(b"\x1b[201~\r");
    process.expect_status("Exported retained copy");
    assert_eq!(std::fs::read(&destination).unwrap(), bytes);
    process.send(b"\x11");
    process.expect("discard retained stream history");
    process.send(b"\x1b[Z\r");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Keyboard focus and pointer paging remain usable at the minimum supported size.
#[test]
fn picker_retains_draft_through_resize_and_supports_controls_at_minimum_size() {
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("original.txt");
    std::fs::write(&original, "original document").unwrap();
    for index in 0..140 {
        std::fs::write(directory.path().join(format!("entry-{index:03}")), "entry").unwrap();
    }
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&original));
    process.expect_status("Ready");
    process.resize(40, 8);
    process.send(b"\x0f");
    process.expect("[›]");
    process.expect("> entry-000");
    process.send(b"\x1b[B");
    process.expect("/entry-001");
    process.send(b"\x1b[17~\x1b[17~");
    process.expect(">Up<");
    process.click_label("[›]", 1);
    process.expect("> entry-128");
    process.expect("/entry-128");
    process.click_label("entry-128", 1);
    process.send(b"\x1b[17~\x01entry-139");
    process.expect("> entry-139");
    // The hidden picker keeps its highlighted row through a tiny size.
    process.resize(38, 7);
    process.expect_absent("Open file");
    process.expect("Escape Cancel");
    process.resize(40, 8);
    process.expect("> entry-139");
    // An ignored Enter changes nothing on screen, and terminal input and the
    // resize signal are delivered separately. Escape after it is the one key a
    // hidden picker obeys: once the tiny screen's hint changes from Cancel to
    // Quit, the editor has read the Enter before it at 38×7.
    process.resize(38, 7);
    process.expect("Escape Cancel");
    process.send(b"\r\x1b");
    process.expect_absent("Escape Cancel");
    process.expect("Quit");
    process.resize(40, 8);
    process.expect_absent("Open file");
    // Typing reaches the editor after any open the Enter might have asked
    // for, so the text lands in original.txt only if Enter opened nothing.
    process.send(b"X");
    process.expect_body("Xoriginal document", support::timeout());
    process.send(b"\x11");
    process.expect_quit_confirmation("original.txt");
    process.send(b"\t\t\r");
    assert!(process.wait().success());
    process.assert_restored();
}

/// The primary button uses the surface that last submitted a target.
#[test]
fn picker_primary_button_follows_the_last_explicit_target() {
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("original.txt");
    std::fs::write(&original, "original document").unwrap();
    let nested = directory.path().join("nested");
    std::fs::create_dir(&nested).unwrap();
    std::fs::write(nested.join("picked.txt"), "selected document").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&original));
    process.expect_status("Ready");
    process.send(b"\x0f");
    process.expect("Open file");
    process.send(b"\t\x01nes");
    process.expect("Path nes");
    process.send(b"\x1b[Z\r");
    process.expect("> picked.txt");
    process.click_label("[Open]", 1);
    process.expect_body("selected document", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A double click uses the same file/directory activation as keyboard Enter.
#[test]
fn picker_double_click_enters_folder_and_opens_file() {
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("original.txt");
    let folder = directory.path().join("nested");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(&original, "original").unwrap();
    std::fs::write(folder.join("picked.txt"), "selected file payload").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&original));
    process.expect_status("Ready");
    process.send(b"\x0f");
    process.expect("Open file");
    process.click_label("nested/", 2);
    process.click_label("picked.txt", 2);
    process.expect_body("selected file payload", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// The Path field colors directories and separators, and a click on a
/// directory segment browses that directory in a real terminal.
#[test]
fn picker_path_segment_click_browses_that_directory() {
    let directory = tempfile::tempdir().unwrap();
    let inner = directory.path().join("outer-dir/inner-dir");
    std::fs::create_dir_all(&inner).unwrap();
    let original = inner.join("original.txt");
    std::fs::write(&original, "original").unwrap();
    std::fs::write(
        directory.path().join("outer-dir/sibling.txt"),
        "sibling payload",
    )
    .unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&original));
    process.expect_status("Ready");
    process.send(b"\x0f");
    process.expect("Open file");
    process.expect("> original.txt");
    let (row, column) = process.label_position("outer-dir");
    let (row, column) = (row as u16 - 1, column as u16 - 1);
    // Fixed 256-colour accents: blue directories, orange separators.
    screen_color(&mut process, row, column, vt100::Color::Idx(32));
    screen_color(&mut process, row, column + 9, vt100::Color::Idx(166));
    process.click_label("outer-dir", 1);
    process.expect("> inner-dir/");
    process.expect("sibling.txt");
    process.click_label("sibling.txt", 2);
    process.expect_body("sibling payload", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// No-argument launch presents existing commands without allocating a scratch.
#[test]
fn fresh_launch_waits_for_explicit_new_scratch() {
    let state = tempfile::tempdir().unwrap();
    let profile = state.path().join("state");
    let launch =
        || PtyChild::editor_with_state(Some("xterm-256color"), [] as [&str; 0], Some(&profile));
    let mut process = launch();
    process.expect_body("Open File (Ctrl+O)", support::timeout());
    process.expect_body("New Scratch (Ctrl+N)", support::timeout());
    process.expect_absent("Untitled");
    process.send(b"\x11");
    assert!(process.wait().success());
    let mut process = launch();
    process.expect_body("New Scratch (Ctrl+N)", support::timeout());
    process.click_label("New Scratch (Ctrl+N)", 1);
    process.expect_status("Ready");
    process.expect("Untitled 1");
    process.send(b"retained welcome scratch");
    process.expect_body("retained welcome scratch", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();

    let missing = state.path().join("missing-startup");
    let mut process =
        PtyChild::editor_with_state(Some("xterm-256color"), [&missing], Some(&profile));
    process.expect("Open missing-startup:");
    process.send(b"\r");
    process.choose_session("default");
    process.expect_body("retained welcome scratch", support::timeout());
    process.expect_active_tab("~Untitled 1");
    process.expect_absent("Untitled 2");
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// Opt-in system copy sends an OSC 52 write as well as filling the internal clipboard.
#[test]
fn enabled_system_copy_sends_terminal_clipboard_request() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("ede");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("config.toml"),
        "[clipboard]\ncopy_to_system = true\n",
    )
    .unwrap();
    let file = directory.path().join("clip.txt");
    std::fs::write(&file, "界\nz").unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [&file],
        None,
        Some(directory.path()),
        None,
    );
    process.expect_status("Ready");
    process.send(b"\x01\x03");
    process.expect_raw("\x1b]52;c;55WMCno=\x1b\\");
    process.expect_status("Terminal copy sent | unconfirmed");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A temporarily paused terminal reader must not lose the session mid-frame.
#[test]
fn maximum_clipboard_frame_survives_a_paced_terminal_reader() {
    use base64::Engine;

    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("ede");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("config.toml"),
        "[clipboard]\ncopy_to_system = true\nremote_copy_limit = 32\nremote_copy_unit = \"KB\"\n",
    )
    .unwrap();
    let file = directory.path().join("clip.txt");
    let bytes = vec![b'x'; 32_000];
    std::fs::write(&file, &bytes).unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [&file],
        None,
        Some(directory.path()),
        None,
    );
    process.resize(40, 8);
    process.expect_status("Ready");
    process.send(b"\x01");
    process.expect_status("Col 32001");
    process.reset_output();
    process.send(b"\x18");
    let mut prefix = Vec::new();
    let deadline = support::deadline();
    while !prefix.ends_with(b"\x1b]52;") {
        let mut byte = [0];
        match process.master.read(&mut byte) {
            Ok(1) => prefix.push(byte[0]),
            Ok(_) => thread::sleep(Duration::from_millis(1)),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(error) => panic!("PTY read: {error}"),
        }
        assert!(Instant::now() < deadline, "clipboard frame did not begin");
    }
    thread::sleep(Duration::from_millis(150));
    process.parser.process(&prefix);
    process.output.extend_from_slice(&prefix);
    let payload = base64::engine::general_purpose::STANDARD.encode(&bytes);
    process.expect_raw(&format!("\x1b]52;c;{payload}\x1b\\"));
    process.expect_status("Terminal copy sent | unconfirmed");
    process.send(b"\x16\x13");
    process.expect_status("Saved");
    assert_eq!(std::fs::read(file).unwrap(), bytes);
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Backpressure during OSC delivery preserves external signal status and termios.
///
/// The selection is 1 MiB, far more than a PTY buffers, so the frame is
/// certainly blocked when the signal arrives. The frame is never completed:
/// after its start the output ends inside the payload, or the frame is
/// cancelled (CAN) before any terminator.
#[test]
fn clipboard_backpressure_preserves_signal_exit_status() {
    const SIZE: usize = 1 << 20;
    for signal in [Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP] {
        let directory = tempfile::tempdir().unwrap();
        let config = directory.path().join("ede");
        std::fs::create_dir(&config).unwrap();
        std::fs::write(
            config.join("config.toml"),
            "[clipboard]\ncopy_to_system = true\n",
        )
        .unwrap();
        let file = directory.path().join("clip.txt");
        std::fs::write(&file, vec![b'x'; SIZE]).unwrap();
        let mut process = PtyChild::editor_with_options(
            Some("xterm-256color"),
            [&file],
            None,
            Some(directory.path()),
            None,
        );
        process.resize(40, 8);
        process.expect_status("Ready");
        let pid = process.editor_pid();
        process.send(b"\x01");
        process.expect_status(&format!("Col {}", SIZE + 1));
        process.reset_output();
        process.send(b"\x03");
        let deadline = support::deadline();
        let mut prefix = Vec::new();
        while !prefix.ends_with(b"\x1b]52;") {
            let mut byte = [0];
            match process.master.read(&mut byte) {
                Ok(1) => prefix.push(byte[0]),
                Ok(_) => thread::sleep(Duration::from_millis(1)),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("PTY read: {error}"),
            }
            assert!(Instant::now() < deadline, "clipboard frame did not begin");
        }
        kill(pid, signal).unwrap();
        // Keep the tty open without draining it until the editor leaves the writer.
        let deadline = support::deadline();
        while kill(pid, None).is_ok() {
            assert!(Instant::now() < deadline, "signal did not stop the editor");
            thread::sleep(Duration::from_millis(5));
        }
        process.parser.process(&prefix);
        // Everything the editor wrote after the frame began.
        let mut rest = Vec::new();
        let mut bytes = vec![0; 64 * 1024];
        loop {
            match process.master.read(&mut bytes) {
                Ok(0) => break,
                Ok(count) => rest.extend_from_slice(&bytes[..count]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.raw_os_error() == Some(libc::EIO) => break,
                Err(error) => panic!("PTY read: {error}"),
            }
        }
        let payload = rest
            .iter()
            .position(|&byte| !byte.is_ascii_alphanumeric() && !b"+/=c;".contains(&byte))
            .unwrap_or(rest.len());
        assert!(
            payload < SIZE / 3 * 4,
            "the whole frame was sent before the signal"
        );
        // What follows is a cancellation or the launcher shell's own text
        // after the editor exited, never a terminator (ESC \\) from ede.
        assert_ne!(
            rest.get(payload),
            Some(&0x1b),
            "the frame was ended without cancelling it: {:?}",
            &rest[payload..(payload + 8).min(rest.len())]
        );
        process.parser.process(&rest);
        process.output.extend_from_slice(&rest);
        assert_eq!(process.wait().code(), Some(128 + signal as i32));
        assert_eq!(process.restored.as_ref().unwrap(), &process.original);
    }
}

/// An oversized system request retains the complete internal clipboard.
#[test]
fn oversized_system_copy_is_internal_and_round_trips() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("ede");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("config.toml"),
        "[clipboard]\ncopy_to_system = true\nremote_copy_limit = 8\nremote_copy_unit = \"KB\"\n",
    )
    .unwrap();
    let file = directory.path().join("clip.txt");
    let text = format!("{}x", "é".repeat(4_000));
    std::fs::write(&file, &text).unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [&file],
        None,
        Some(directory.path()),
        None,
    );
    process.expect_status("Ready");
    process.send(b"\x01\x03");
    process.expect_status("Over 8 KB limit");
    assert!(!process.output.windows(5).any(|bytes| bytes == b"\x1b]52;"));
    process.send(b"\x1b[1;5F\x16\x13");
    process.expect_status("Saved");
    assert_eq!(std::fs::read_to_string(file).unwrap(), text.repeat(2));
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Legacy System opts into automatic routing and keeps oversized terminal copies.
#[test]
fn oversized_legacy_system_copy_is_retained() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("ede");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("config.toml"),
        "[clipboard]\nmode = \"system\"\nremote_copy_limit = 8\nremote_copy_unit = \"KB\"\n",
    )
    .unwrap();
    let file = directory.path().join("clip.txt");
    let text = "x".repeat(8193);
    std::fs::write(&file, &text).unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [&file],
        None,
        Some(directory.path()),
        None,
    );
    process.expect_status("Ready");
    process.send(b"\x01\x03");
    process.expect_status("Copied internally | Over 8 KB limit");
    assert!(!process.output.windows(5).any(|bytes| bytes == b"\x1b]52;"));
    process.send(b"\x1b[1;5F\x16\x13");
    process.expect_status("Saved");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), text.repeat(2));
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Active stdin can copy by way of the controlling terminal, while Cut stays read-only.
#[test]
fn system_clipboard_uses_the_separate_tty_during_a_pipe() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("ede");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("config.toml"),
        "[clipboard]\ncopy_to_system = true\n",
    )
    .unwrap();
    let (mut process, mut producer) = piped_editor_with_options(&[], Some(directory.path()));
    producer.write_all(b"abc\n").unwrap();
    process.expect_body("abc", support::timeout());
    process.expect_status("User config");
    process.send(b"\x01\x03");
    process.expect_raw("\x1b]52;c;YWJjCg==\x1b\\");
    process.reset_output();
    process.send(b"\x18");
    process.expect_status("Document is read-only");
    assert!(!process.output.windows(5).any(|bytes| bytes == b"\x1b]52;"));
    drop(producer);
    process.expect_status("Editable scratch");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Legacy opt-out survives an unrelated save and can be removed by Restore Defaults.
#[test]
fn clipboard_opt_out_survives_save_and_restore_defaults_removes_it() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("ede");
    std::fs::create_dir(&config).unwrap();
    let config_file = config.join("config.toml");
    std::fs::write(
        &config_file,
        "[clipboard]\ncopy_to_system = false # private\n",
    )
    .unwrap();
    let source = directory.path().join("source.txt");
    let other = directory.path().join("other.txt");
    std::fs::write(&source, "abc").unwrap();
    std::fs::write(&other, "outside").unwrap();
    let launch = |safe| {
        let mut args = vec![source.as_os_str(), other.as_os_str()];
        if safe {
            args.insert(0, std::ffi::OsStr::new("--safe-config"));
        }
        PtyChild::editor_with_options(
            Some("xterm-256color"),
            args,
            None,
            Some(directory.path()),
            None,
        )
    };
    let mut process = launch(false);
    process.expect_status("Ready");
    process.send(b"\x1b[15~");
    process.expect("Show line numbers");
    show_recovery(&mut process, "[Recovery]");
    process.send(b"\r\x7f2\t\r");
    process.expect_status("Settings saved");
    assert!(
        std::fs::read_to_string(&config_file)
            .unwrap()
            .contains("copy_to_system = false # private")
    );
    process.send(b"\x1b");
    process.expect_absent("Settings ·");

    let check_private = |process: &mut PtyChild| {
        process.reset_output();
        process.send(b"\x01\x18");
        process.expect_status("Cut internally");
        process.send(b"\x1a\x1b[19~");
        process.expect_body("outside", support::timeout());
        process.send(b"\x01\x16");
        process.expect_body("abc", support::timeout());
        process.send(b"\x1a");
        process.expect_body("outside", support::timeout());
        assert!(!process.output.windows(5).any(|bytes| bytes == b"\x1b]52;"));
        process.send(b"\x1b[18~");
        process.expect_body("abc", support::timeout());
    };
    check_private(&mut process);

    process.send(b"\x1b[15~");
    process.click_label("Restore Defaults", 1);
    process.click_label("[Save]", 1);
    process.expect_status("Settings saved");
    assert!(
        !std::fs::read_to_string(&config_file)
            .unwrap()
            .contains("copy_to_system")
    );
    process.send(b"\x1b");
    process.expect_absent("Settings ·");
    process.send(b"\x01\x03");
    process.expect_raw("\x1b]52;c;YWJj\x1b\\");
    process.send(b"\x11");
    assert!(process.wait().success());

    let mut safe = launch(true);
    safe.expect_status("Ready");
    check_private(&mut safe);
    safe.send(b"\x11");
    assert!(safe.wait().success());
}

/// Earlier accepted input is applied before a close prompt, even at a fresh tab.
#[test]
fn close_unnamed_save_as_cancel_collision_and_success() {
    let directory = tempfile::tempdir().unwrap();
    let other = directory.path().join("existing.txt");
    let saved = directory.path().join("saved.txt");
    std::fs::write(&other, "untouched").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&other));
    process.expect_status("Ready");
    process.send(b"\x0e");
    process.expect("Untitled 1");
    process.send(b"local edits\x17");
    process.expect("Close — Untitled 1");
    process.send(b"\t\r");
    process.expect("Save As (new path)");
    process.send(b"\x1b");
    process.expect_body("local edits", support::timeout());
    process.expect_absent("Save As (new path)");
    process.send(b"\x17");
    process.expect("Close — Untitled 1");
    process.send(b"\t\r");
    process.expect("Save As (new path)");
    process.send(other.as_os_str().as_encoded_bytes());
    process.send(b"\r");
    process.expect("Destination exists");
    process.send(b"\x1b");
    process.expect_body("local edits", support::timeout());
    process.expect_absent("Save As (new path)");
    process.expect_absent("Details");
    process.send(b"\x17");
    process.expect("Close — Untitled 1");
    process.send(b"\t\r");
    process.expect("Save As (new path)");
    process.send(saved.as_os_str().as_encoded_bytes());
    process.send(b"\r");
    process.expect_body("untouched", support::timeout());
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), "local edits");
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "untouched");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Report every startup error, retain successful neighbors, and fall back if all fail.
#[test]
fn startup_reports_each_failure_and_falls_back() {
    let directory = tempfile::tempdir().unwrap();
    let a = directory.path().join("missing-A");
    let b = directory.path().join("missing-B");
    let good = directory.path().join("-dash");
    std::fs::write(&good, "dash body").unwrap();
    let mut process = PtyChild::editor_with_args(
        Some("xterm-256color"),
        [
            std::ffi::OsStr::new("--"),
            a.as_os_str(),
            good.as_os_str(),
            b.as_os_str(),
        ],
    );
    process.expect("Open missing-A:");
    process.send(b"\r");
    process.expect("Open missing-B:");
    process.expect("Details");
    process.send(b"\r");
    process.expect_absent("Details");
    process.expect_body("dash body", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();

    // A pipe fails at the start as well. That a file is not UTF-8 is seen
    // when it is read, which is when its tab is shown.
    let pipe = directory.path().join("pipe");
    nix::unistd::mkfifo(&pipe, nix::sys::stat::Mode::S_IRUSR).unwrap();
    let binary = directory.path().join("binary");
    std::fs::write(&binary, b"\xff\xfe\xfd").unwrap();
    let mut process =
        PtyChild::editor_with_args(Some("xterm-256color"), [&a, &pipe, &good, &binary]);
    process.expect("Open missing-A:");
    process.send(b"\r");
    process.expect("Open pipe:");
    process.send(b"\r");
    process.expect_absent("Details");
    process.expect_body("dash body", support::timeout());
    process.expect_absent("Open binary:");
    process.send(b"\x1b[19~");
    process.expect("Open binary:");
    process.expect("Unsupported text encoding");
    process.expect("[Close Tab]");
    process.send(b"\r");
    process.expect_absent("Details");
    process.expect_active_tab("! binary");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();

    let mut process = PtyChild::editor_with_args(Some("xterm-256color"), [&a, &b]);
    process.expect("Open missing-A:");
    process.send(b"\r");
    process.expect("Open missing-B:");
    process.expect("Details");
    process.send(b"\r");
    process.expect_absent("Details");
    process.click_label("Tabs", 1);
    process.expect("missing-A");
    process.expect("missing-B");
    process.send(b"\x1b");
    process.expect_absent("┌ Tabs ");
    process.click_label("[Quit]", 1);
    assert!(process.wait().success());
    process.assert_restored();
}

/// The overflow list closes an inactive tab by mouse and rejects a stale strip release.
#[test]
fn mouse_tabs_overflow_and_stale_release() {
    let directory = tempfile::tempdir().unwrap();
    let names: Vec<_> = (0..7)
        .map(|n| directory.path().join(format!("tab-{n}")))
        .collect();
    for (n, path) in names.iter().enumerate() {
        std::fs::write(path, format!("body-{n}")).unwrap();
    }
    let mut process = PtyChild::editor_with_args(Some("xterm-256color"), &names);
    process.expect_body("body-0", support::timeout());
    process.expect_status("Ready");
    // The other tabs open in the background after the first is ready. Wait
    // until the next tab is in the strip, so both the press and F8 have a
    // target.
    process.expect("tab-1");
    process.send(b"\x1b[<0;14;1M\x1b[19~"); // Press the next tab, then switch via F8.
    process.expect_body("body-1", support::timeout());
    process.send(b"\x1b[<0;14;1m");
    // Later tabs may still be loading and reflow the strip under the click.
    process.click_label_until("[Tabs]", "┌ Tabs ");
    process.expect("tab-6");
    // Pending startup loads can still change the layout between a press and release.
    process.expect_absent("…");
    process.expect_absent("↓");
    process.click_label(" tab-5", 2);
    process.expect_body("body-5", support::timeout());
    process.send(b"\x1b[18~\x1b[18~\x1b[18~\x1b[18~");
    process.expect_body("body-1", support::timeout());
    process.click_label("[Tabs]", 1);
    process.expect("┌ Tabs ");
    process.click_label("tab-6", 1);
    let (row, column) = process.label_position("tab-6");
    background_color(
        &mut process,
        row as u16 - 1,
        column as u16 - 1,
        vt100::Color::Idx(6),
    );
    process.resize(40, 8);
    process.expect("┌ Tabs ");
    process.expect("[Back]");
    process.expect("[Details]");
    // At 40×8 the actions have short labels and take a second row above Back.
    process.expect("│                   [Details] [Pin]│");
    process.expect("│[Back]      [Group] [Move] [Close]│");
    screen_color(&mut process, 5, 24, vt100::Color::Idx(166));
    screen_color(&mut process, 5, 31, vt100::Color::Idx(1));
    process.click_label("[Close]", 1);
    process.expect_absent("┌ Tabs ");
    process.resize(40, 8);
    process.expect("Tabs");
    process.expect_status("Ready");
    process.send(b"\x1b[18~\x1b[18~");
    process.expect_body("body-5", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Long headings truncate, hidden tabs are counted by arrows, and arrow
/// clicks and the wheel (vertical and horizontal) scroll the strip without
/// switching tabs. Switching tabs brings the active tab back into view.
#[test]
fn tab_strip_overflow_arrows_and_wheel() {
    let directory = tempfile::tempdir().unwrap();
    let names: Vec<_> = (0..7)
        .map(|n| {
            directory
                .path()
                .join(format!("release-notes-for-quarter-{n}.md"))
        })
        .collect();
    for (n, path) in names.iter().enumerate() {
        std::fs::write(path, format!("body-{n}")).unwrap();
    }
    let mut process = PtyChild::editor_with_args(Some("xterm-256color"), &names);
    process.expect_body("body-0", support::timeout());
    process.expect_status("Ready");
    process.expect_absent("↓");
    process.expect("5›│ [Session 1]");
    process.expect("release-notes-");
    assert!(!process.parser.screen().contents().contains('‹'));
    // Wheel down, then right, over the strip each show one later tab.
    process.send(b"\x1b[<65;10;1M");
    process.expect("‹1  │");
    process.expect("4›│");
    process.send(b"\x1b[<67;10;1M");
    process.expect("‹2  │");
    process.expect("3›│");
    process.expect_body("body-0", support::timeout());
    // Wheel up and the left arrow each show one earlier tab.
    process.send(b"\x1b[<64;10;1M");
    process.expect("‹1  │");
    process.click_label("‹1", 1);
    process.expect_absent("‹");
    process.expect("5›│");
    // Clicking the right arrow scrolls, and clicking a visible heading
    // switches to it without moving the strip.
    process.click_label("5›", 1);
    process.expect("‹1  │");
    let (_, column) = process.label_position("‹1  │");
    let heading = column + 5;
    process.send(format!("\x1b[<0;{heading};1M\x1b[<0;{heading};1m").as_bytes());
    process.expect_body("body-1", support::timeout());
    process.expect_status("Ready");
    process.expect("‹1  │");
    // A keyboard switch returns the strip to show the new active tab.
    process.send(b"\x1b[18~\x1b[18~");
    process.expect_body("body-6", support::timeout());
    process.expect("‹5  │");
    process.expect_absent("4›");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A real interactive shell owns job control: suspend returns cooked mode and fg resumes safely.
#[test]
fn suspend_and_resume_under_job_control() {
    let config = tempfile::tempdir().unwrap();
    let root = config.path().join("ede");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(
        root.join("config.toml"),
        "[keybindings.global]\nquit = ['Ctrl+B']",
    )
    .unwrap();
    let mut shell = Command::new("/bin/sh");
    shell.arg("-i").env("XDG_CONFIG_HOME", config.path());
    let mut process = PtyChild::spawn(shell);
    process.expect_raw("EDE_TEST_PROMPT>");
    // Shells can select their own cooked settings; capture exactly what the application inherits.
    process.original = termios::tcgetattr(&process.slave).unwrap();
    process.reset_output();
    process.send(
        format!(
            "/bin/sh -c 'printf \"EDE_PID:%s\\n\" \"$$\"; exec \"$1\"' ede-child '{}'\n",
            env!("CARGO_BIN_EXE_ede")
        )
        .as_bytes(),
    );
    process.expect_status("User config");
    process.expect_body("New Scratch", support::timeout());
    let foreground = process.editor_pid();
    process.reset_output();
    process.send(b"\x1bOP");
    process.expect("Cmd aliases require");
    process.send(b"\t\r");
    process.expect_raw("EDE_TEST_PROMPT>");
    process.assert_restored();
    process.resize(60, 16);
    process.reset_output();
    process.send(b"fg\n");
    process.expect("Cmd aliases require");
    assert!(kill(foreground, None).is_ok());
    process.reset_output();
    // External SIGTSTP follows the same cleanup route as the help action.
    kill(foreground, Signal::SIGTSTP).unwrap();
    process.expect_raw("EDE_TEST_PROMPT>");
    process.assert_restored();
    process.reset_output();
    process.send(b"fg\n");
    process.expect("Cmd aliases require");
    process.reset_output();
    process.send(b"\x1b");
    process.expect_absent("Cmd aliases require");
    process.send(b"\x02");
    process.expect_raw("EDE_TEST_PROMPT>");
    process.assert_restored();
    process.send(b"exit\n");
    assert!(process.wait().success());
}

/// File edits, Unicode, guarded quit, undo and acknowledged save points work through actual input.
#[test]
fn open_edit_save_and_dirty_quit_round_trip() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("file with spaces.txt");
    std::fs::write(&path, b"start\r\nsecond").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect_status("Ready");
    process.expect_body("start", support::timeout());
    process.send("\x1b[F界e\u{301}".as_bytes());
    process.expect("start界e\u{301}");
    process.send(b"\x13");
    process.expect_status("Saved");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        "start界e\u{301}\r\nsecond".as_bytes()
    );
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();

    // Reopening exercises the metadata left by the first save as a source baseline.
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect_status("Ready");
    process.expect_body("start界e\u{301}", support::timeout());
    process.send(b"+");
    process.expect_body("+start界e\u{301}", support::timeout());
    process.send(b"\x13");
    process.expect_status("Saved");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        "+start界e\u{301}\r\nsecond".as_bytes()
    );
    process.send(b"!");
    process.expect_body("+!start界e\u{301}", support::timeout());
    process.send(b"\x11");
    process.expect("Unsaved changes");
    process.send(b"\r");
    process.expect_absent("Unsaved changes");
    process.send(b"\x1a");
    process.expect_body("+start界e\u{301}", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
    assert_eq!(
        std::fs::read(&path).unwrap(),
        "+start界e\u{301}\r\nsecond".as_bytes()
    );
}

/// Terminal paste normalizes every received line ending to the destination style.
#[test]
fn terminal_paste_restores_line_breaks() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("pasted.txt");
    for (original, expected) in [
        (&b""[..], &b"one\ntwo\n\nthree\nfour\nfive\n!"[..]),
        (
            &b"original\r\nother\n"[..],
            &b"one\r\ntwo\r\n\r\nthree\r\nfour\r\nfive\r\n!original\r\nother\n"[..],
        ),
    ] {
        std::fs::write(&path, original).unwrap();
        let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
        process.expect_status("Ready");
        process.send(b"\x1b[200~one\rtwo\r\rthree\r\nfour\nfive\r\x1b[201~");
        process.expect_body("five", support::timeout());
        process.send(b"!\x13");
        process.expect_status("Saved");
        assert_eq!(std::fs::read(&path).unwrap(), expected);
        process.send(b"\x11");
        assert!(process.wait().success());
        process.assert_restored();
    }
}

/// Settings changes apply immediately only when the open document lacks a line ending.
#[test]
fn default_line_ending_applies_to_open_documents_without_endings() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("paste.txt");
    let config = directory.path().join("ede/config.toml");
    std::fs::write(&path, "seed").unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [&path],
        None,
        Some(directory.path()),
        None,
    );
    process.resize(40, 8);
    process.expect_status("Ready");
    process.send(b"\x1b[15~");
    // Settings opens on Editor with Show line numbers focused; Default
    // line ending is four rows down, after Numbering and the two
    // Multiple carets rows.
    process.expect("[Editor]");
    process.expect(">Show line numbers · On");
    process.send(b"\x1b[B\x1b[B\x1b[B\x1b[B");
    process.expect(">Default line ending · LF");
    process.send(b"\r");
    process.expect("Default line ending · CRLF");
    assert!(!config.exists());
    process.click_label("[Discard]", 1);
    process.expect("Discard unsaved settings?");
    process.click_label("[Discard]", 1);
    process.expect("Default line ending · LF");
    process.send(b"\r");
    process.expect("Default line ending · CRLF");
    process.click_label("[Save]", 1);
    process.expect_status("Settings saved");
    assert!(
        std::fs::read_to_string(&config)
            .unwrap()
            .contains("[editor]\ndefault_line_ending = \"crlf\"")
    );
    // The sidebar needs a row per section, so 64x10 is its smallest size.
    process.resize(64, 10);
    process.click_label("[Keyboard Shortcuts]", 1);
    process.expect(">Keyboard Shortcuts<");
    process.expect("App commands");
    process.send(b"\r\x1b[C");
    process.expect("Editing text");
    process.expect("[Keyboard Shortcuts]");
    process.send(b"\x1b");
    process.expect_absent("Keyboard Shortcuts");
    process.resize(80, 24);
    run_action(&mut process, "Tabs", 2);
    process.expect("Line ending: CRLF");
    process.send(b"\x1b");
    process.expect_absent("Tab Details");
    process.send(b"\r\x1b[200~first\nsecond\x1b[201~");
    process.expect_body("secondseed", support::timeout());
    process.send(b"\x13");
    process.expect_status("Saved");
    assert_eq!(std::fs::read(&path).unwrap(), b"\r\nfirst\r\nsecondseed");

    process.resize(80, 24);
    process.send(b"\x1b[15~");
    process.click_label("[Editor]", 1);
    process.click_label("Default line ending · CRLF", 1);
    process.expect("Default line ending · LF");
    process.click_label("[Save]", 1);
    process.expect_status("Settings saved");
    assert!(
        std::fs::read_to_string(&config)
            .unwrap()
            .contains("default_line_ending = \"lf\"")
    );
    process.send(b"\x1b");
    process.expect_absent("Show line numbers");
    run_action(&mut process, "Tabs", 2);
    process.expect("Line ending: CRLF");
    process.send(b"\x1b");
    process.expect_absent("Tab Details");
    process.send(b"\r\x1b[200~third\nfourth\x1b[201~");
    process.expect_body("fourthseed", support::timeout());
    process.send(b"\x13");
    process.expect_status("Saved");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"\r\nfirst\r\nsecond\r\nthird\r\nfourthseed"
    );

    process.send(b"\x01\x7f");
    run_action(&mut process, "Tabs", 2);
    process.expect("Line ending: LF");
    process.send(b"\x1b");
    process.expect_absent("Tab Details");
    process.send(b"\x1b[200~clean\r\nend\x1b[201~");
    process.expect_body("clean", support::timeout());
    process.send(b"\x13");
    process.expect_status("Saved");
    assert_eq!(std::fs::read(&path).unwrap(), b"clean\nend");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// The terminal parser and document path accept a multi-megabyte paste with one undo unit.
#[test]
fn external_large_paste_save_undo_and_redo() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("pasted.txt");
    let mut process = PtyChild::editor();
    process.expect("Ready");
    let mut payload = "line界\r\n".repeat(262_144);
    payload.push_str("END-PAYLOAD");
    assert!(payload.len() > 1 << 20);
    let started = Instant::now();
    process.send(b"\x1b[200~");
    process.send(payload.as_bytes());
    process.send(b"\x1b[201~");
    process.expect("END-PAYLOAD");
    process.send(b"\x13");
    process.expect("Save As (new path)");
    process.send(path.as_os_str().as_encoded_bytes());
    process.send(b"\r");
    process.expect_status("Saved");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        payload.replace("\r\n", "\n").as_bytes()
    );
    eprintln!(
        "external paste: {} bytes, receive/render/save {:?}",
        payload.len(),
        started.elapsed()
    );
    process.send(b"\x1a\x11");
    process.expect("Unsaved changes");
    process.send(b"\r");
    thread::sleep(Duration::from_millis(30));
    process.send(b"\x19\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A dirty Quit prompt requested at tiny geometry is usable once visible.
#[test]
fn dirty_quit_at_tiny_size_requires_visible_confirmation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("guarded.txt");
    std::fs::write(&path, "").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect("Ready");
    process.send(b"work");
    process.expect_body("work", support::timeout());
    process.resize(20, 4);
    process.expect("Resize");
    process.send(b"\x11");
    process.expect("Escape Cancel");
    process.resize(80, 24);
    process.expect("Unsaved changes");
    process.send(b"\x1b");
    process.expect_absent("Unsaved changes");
    process.send(b"\x11");
    process.expect("Unsaved changes");
    process.send(b"\t\t\r");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Synthetic protocol delivery exercises Cmd/Super and exact Shift, then restores the pushed mode.
#[test]
fn enhanced_cmd_delivery_and_restoration() {
    // Answer the capability query before anything waits for settings: ede
    // acquires the enhanced mode only for a reply within 500 ms of start.
    let mut process = PtyChild::editor_with_term(Some("xterm-256color"));
    process.expect_raw("\x1b[?u");
    process.reply(b"\x1b[?1u");
    process.expect_raw("\x1b[>1u");
    process.new_scratch();
    process.send(b"\x1b[115;10u");
    process.expect("Save As (new path)");
    process.send(b"\x1b");
    process.expect_absent("Save As (new path)");
    process.send(b"\x1b[113;9u");
    assert!(process.wait().success());
    process.assert_restored();
    assert!(process.output.windows(5).any(|bytes| bytes == b"\x1b[<1u"));
}

/// I02: checkpoint/restore a large scratch while a GiB refresh keeps another tab usable.
#[test]
#[ignore = "large recovery/refresh benchmark: EDE_BENCH_MIB=1024 EDE_PASTE_MIB=64"]
fn large_recovery_and_refresh_benchmark() {
    use std::os::unix::fs::{FileExt, MetadataExt};
    let mib: u64 = std::env::var("EDE_BENCH_MIB")
        .unwrap_or_else(|_| "1024".into())
        .parse()
        .unwrap();
    let scratch_mib: u64 = std::env::var("EDE_PASTE_MIB")
        .unwrap_or_else(|_| "64".into())
        .parse()
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("state");
    let path = directory.path().join("large");
    let replacement = directory.path().join("replacement");
    let companion = directory.path().join("companion");
    let mut chunk = vec![b'x'; 1 << 20];
    for index in (63..chunk.len()).step_by(64) {
        chunk[index] = b'\n';
    }
    for (fixture, marker) in [
        (&path, b"ORIGINAL".as_slice()),
        (&replacement, b"REFRESHED".as_slice()),
    ] {
        let mut file = File::create(fixture).unwrap();
        for index in 0..mib {
            file.write_all(&chunk).unwrap();
            if (index + 1).is_multiple_of(8) {
                file.sync_data().unwrap();
            }
        }
        file.write_all_at(marker, 0).unwrap();
        file.sync_all().unwrap();
    }
    eprintln!(
        "recovery_refresh fixtures_ready named_bytes={} replacement_bytes={} scratch_MiB={scratch_mib}",
        mib * (1 << 20),
        mib * (1 << 20)
    );
    std::fs::write(&companion, "Companion").unwrap();
    let started = Instant::now();
    let mut process =
        PtyChild::editor_with_state(Some("xterm-256color"), [&path, &companion], Some(&profile));
    process.expect_body("ORIGINAL", Duration::from_secs(120));
    let first_text = started.elapsed();
    process.expect_with_timeout("Ready", Duration::from_secs(120));
    let ready = started.elapsed();
    let pid = process.editor_pid();
    let rss = || {
        let output = Command::new("ps")
            .args(["-o", "rss=", "-p", &pid.as_raw().to_string()])
            .output()
            .unwrap();
        String::from_utf8(output.stdout)
            .unwrap()
            .trim()
            .parse::<u64>()
            .unwrap()
    };
    let mut peak_rss = rss();
    process.send(b"\x0e");
    process.expect("Untitled");
    process.expect_status("Ready");
    let paste_started = Instant::now();
    process.send(b"\x1b[200~");
    for index in 0..scratch_mib * 16 {
        process.send(&chunk[..64 << 10]);
        if index.is_multiple_of(128) {
            peak_rss = peak_rss.max(rss());
        }
    }
    process.send(b"SCRATCH_END\x1b[201~");
    process.expect_body("SCRATCH_END", Duration::from_secs(120));
    let paste_ready = paste_started.elapsed();
    process.send(b"\x1b[18~");
    process.expect_body("Companion", support::timeout());
    std::fs::rename(&replacement, &path).unwrap();
    let refresh_started = Instant::now();
    let mut latency = Vec::new();
    for count in 1..=50 {
        let event = Instant::now();
        process.send(b"Z");
        process.expect_body(&"Z".repeat(count), support::timeout());
        latency.push(event.elapsed().as_secs_f64() * 1000.0);
        peak_rss = peak_rss.max(rss());
        thread::sleep(Duration::from_millis(100));
    }
    process.send(b"\x1b[18~");
    process.expect_body("REFRESHED", Duration::from_secs(120));
    let refresh_visible = refresh_started.elapsed();
    latency.sort_by(f64::total_cmp);
    process.send(b"\x11");
    process.expect("Unsaved changes");
    process.send(b"\t\t\r");
    let quit = Instant::now();
    assert!(process.wait().success());
    let flush = quit.elapsed();
    process.assert_restored();
    let mut object_bytes = 0;
    let mut object_allocated = 0;
    for entry in std::fs::read_dir(profile.join("objects")).unwrap() {
        let metadata = entry.unwrap().metadata().unwrap();
        object_bytes += metadata.len();
        object_allocated += metadata.blocks() * 512;
    }
    let restored_at = Instant::now();
    let mut restored = PtyChild::editor_with_state(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        Some(&profile),
    );
    restored.choose_session("Session 1");
    restored.send(b"\x1b[18~");
    restored.expect_body("SCRATCH_END", Duration::from_secs(120));
    let restore = restored_at.elapsed();
    restored.send(b"\x11");
    assert!(restored.wait().success());
    restored.assert_restored();
    eprintln!(
        "recovery_refresh named_MiB={mib} scratch_MiB={scratch_mib} first_text_ms={:.3} ready_ms={:.3} paste_ready_ms={:.3} refresh_observed_ms={:.3} quit_flush_ms={:.3} restore_ms={:.3} input_p50_ms={:.3} input_p95_ms={:.3} input_max_ms={:.3} sampled_RSS_KiB={peak_rss} recovery_logical_bytes={object_bytes} recovery_allocated_bytes={object_allocated}",
        first_text.as_secs_f64() * 1000.0,
        ready.as_secs_f64() * 1000.0,
        paste_ready.as_secs_f64() * 1000.0,
        refresh_visible.as_secs_f64() * 1000.0,
        flush.as_secs_f64() * 1000.0,
        restore.as_secs_f64() * 1000.0,
        latency[25],
        latency[47],
        latency[49]
    );
    process.report_peak_rss();
}

/// Real allocated-file terminal benchmark; opt in so ordinary tests remain small and repeatable.
#[test]
#[ignore = "large-file benchmark: run explicitly with EDE_BENCH_MIB and EDE_BENCH_CORPUS"]
fn large_file_interactive_benchmark() {
    let mib: u64 = std::env::var("EDE_BENCH_MIB")
        .unwrap_or_else(|_| "1024".into())
        .parse()
        .unwrap();
    let corpus = std::env::var("EDE_BENCH_CORPUS").unwrap_or_else(|_| "ordinary".into());
    let pattern: &[u8] = match corpus.as_str() {
        "ordinary" => b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef012\n",
        "dense" => b"x\n",
        "long" => b"x",
        _ => panic!("invalid corpus"),
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("allocated.txt");
    let mut file = File::create(&path).unwrap();
    let mut chunk = vec![0; 1 << 20];
    for (index, byte) in chunk.iter_mut().enumerate() {
        *byte = pattern[index % pattern.len()];
    }
    let length = mib.checked_mul(1 << 20).unwrap();
    let mut remaining = length;
    let mut lines = 1u64;
    while remaining > 0 {
        let count = remaining.min(chunk.len() as u64) as usize;
        file.write_all(&chunk[..count]).unwrap();
        lines += chunk[..count].iter().filter(|byte| **byte == b'\n').count() as u64;
        remaining -= count as u64;
        if remaining.is_multiple_of(8 << 20) {
            file.sync_data().unwrap();
        }
    }
    file.sync_all().unwrap();
    drop(file);
    eprintln!(
        "fixture={corpus} bytes={length} logical_lines={lines} generated warm on {}",
        directory.path().display()
    );
    let other = directory.path().join("companion.txt");
    std::fs::write(&other, "Companion tab").unwrap();
    let started = Instant::now();
    let mut process = PtyChild::editor_with_args(Some("xterm-256color"), [&path, &other]);
    let first = if corpus == "ordinary" {
        "0123456789abcdef"
    } else {
        "x"
    };
    process.expect_body(first, Duration::from_secs(120));
    let first_text = started.elapsed();
    process.expect_with_timeout("Ready", Duration::from_secs(120));
    let ready = started.elapsed();
    process.send(b"\x1b[19~");
    process.expect_active_tab("companion.txt");
    process.expect_body("Companion tab", support::timeout());
    process.send(b"\x1b[18~");
    process.expect_active_tab("allocated.txt");
    process.expect_body(first, support::timeout());
    let pid = process.editor_pid();
    let rss = || {
        let output = Command::new("ps")
            .args(["-o", "rss=", "-p", &pid.as_raw().to_string()])
            .output()
            .unwrap();
        String::from_utf8(output.stdout)
            .unwrap()
            .trim()
            .parse::<u64>()
            .unwrap()
    };
    let mut sampled_rss = rss();
    let mut latency = Vec::new();
    for count in 1..=40 {
        let event = Instant::now();
        process.send(b"Z");
        process.expect_body(&"Z".repeat(count), support::timeout());
        latency.push(event.elapsed().as_secs_f64() * 1000.0);
        sampled_rss = sampled_rss.max(rss());
    }
    process.send(b"\x07");
    process.expect("Go to [±]line[:[±]cell]");
    let middle = if corpus == "long" {
        // The first 40 edits already shifted the original midpoint by 40 cells.
        format!("1:{}", length / 2 + 41)
    } else {
        format!("{}", lines / 2 + 1)
    };
    process.send(middle.as_bytes());
    process.send(b"\rB");
    process.expect_body("B", Duration::from_secs(120));
    sampled_rss = sampled_rss.max(rss());
    process.send(b"\x1b[1;5FC");
    process.expect_body("C", Duration::from_secs(120));
    process.send(b"\x13");
    // Continue navigation and typing while the immutable save is in flight.
    process.send(b"\x1b[1;5HD");
    process.expect_body("D", Duration::from_secs(120));
    process.expect_with_timeout("Saved", Duration::from_secs(120));
    sampled_rss = sampled_rss.max(rss());
    latency.sort_by(f64::total_cmp);
    eprintln!(
        "UI corpus={corpus} MiB={mib} first_text_ms={:.3} ready_ms={:.3} ordinary_samples={} p50_ms={:.3} p95_ms={:.3} max_ms={:.3} sampled_max_editor_RSS_KiB={sampled_rss}",
        first_text.as_secs_f64() * 1000.0,
        ready.as_secs_f64() * 1000.0,
        latency.len(),
        latency[latency.len() / 2],
        latency[latency.len() * 95 / 100],
        latency.last().unwrap()
    );
    // The later D was not in the captured save, so normal quit must still protect it.
    process.send(b"\x11");
    process.expect("Unsaved changes");
    process.send(b"\t\t\r");
    assert!(process.wait().success());
    process.assert_restored();
    process.report_peak_rss();
    let file = File::open(&path).unwrap();
    assert_eq!(file.metadata().unwrap().len(), length + 42);
    let mut reader = io::BufReader::new(file);
    let mut actual = vec![0; chunk.len()];
    check_saved_chunk(&mut reader, &mut actual, &[b'Z'; 40]);
    let mut remaining = length;
    let mut newlines = lines / 2;
    let mut inserted = false;
    while remaining > 0 {
        let count = remaining.min(chunk.len() as u64) as usize;
        let expected = &chunk[..count];
        let middle = if inserted {
            None
        } else if corpus == "long" {
            let start = length - remaining;
            (start..start + count as u64)
                .contains(&(length / 2))
                .then(|| (length / 2 - start) as usize)
        } else if newlines == 0 {
            Some(0)
        } else {
            memchr::memchr_iter(b'\n', expected).find_map(|index| {
                newlines -= 1;
                (newlines == 0).then_some(index + 1)
            })
        };
        if let Some(middle) = middle {
            check_saved_chunk(&mut reader, &mut actual, &expected[..middle]);
            check_saved_chunk(&mut reader, &mut actual, b"B");
            check_saved_chunk(&mut reader, &mut actual, &expected[middle..]);
            inserted = true;
        } else {
            check_saved_chunk(&mut reader, &mut actual, expected);
        }
        remaining -= count as u64;
    }
    assert!(inserted, "expected a middle edit");
    check_saved_chunk(&mut reader, &mut actual, b"C");
    assert_eq!(reader.read(&mut actual).unwrap(), 0);
}

/// Compare all saved bytes in chunks without loading a file-sized expected value.
fn check_saved_chunk(reader: &mut impl Read, actual: &mut [u8], expected: &[u8]) {
    let actual = &mut actual[..expected.len()];
    reader.read_exact(actual).unwrap();
    if actual != expected {
        let first = actual
            .iter()
            .zip(expected)
            .position(|(actual, expected)| actual != expected)
            .unwrap();
        panic!(
            "saved chunk differs at byte {first} ({} vs {})",
            actual[first], expected[first]
        );
    }
}

/// Search/replace over a real larger-than-cache fixture while measuring live input.
#[test]
#[ignore = "search resource benchmark: EDE_BENCH_MIB=1024 EDE_BENCH_CORPUS=ordinary|dense|long"]
fn large_search_and_replace_benchmark() {
    let mib: u64 = std::env::var("EDE_BENCH_MIB")
        .unwrap_or_else(|_| "1024".into())
        .parse()
        .unwrap();
    let corpus = std::env::var("EDE_BENCH_CORPUS").unwrap_or_else(|_| "ordinary".into());
    assert!(mib > 0);
    let marker_stride = std::env::var("EDE_BENCH_MARKER_STRIDE_MIB")
        .map_or(1, |value| value.parse::<u64>().unwrap());
    assert!(marker_stride > 0);
    let matches = mib.div_ceil(marker_stride);
    let has_exact_count = |screen: &str, label: &str| {
        let count = format!("{matches} {label}");
        screen
            .match_indices(&count)
            .any(|(index, _)| index == 0 || !screen.as_bytes()[index - 1].is_ascii_digit())
    };
    let pattern: &[u8] = match corpus.as_str() {
        "ordinary" => b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef012\n",
        "dense" => b"x\n",
        "long" => b"x",
        _ => panic!("unknown corpus"),
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("search-benchmark");
    let mut chunk = vec![0; 1 << 20];
    for (index, byte) in chunk.iter_mut().enumerate() {
        *byte = pattern[index % pattern.len()];
    }
    let mut marked = chunk.clone();
    marked[..10].copy_from_slice(b"SEEK_TOKEN");
    let mut file = File::create(&path).unwrap();
    for index in 0..mib {
        let block = if index.is_multiple_of(marker_stride) {
            &marked
        } else {
            &chunk
        };
        file.write_all(block).unwrap();
        if (index + 1).is_multiple_of(8) {
            file.sync_data().unwrap();
        }
    }
    file.sync_all().unwrap();
    drop(file);
    eprintln!(
        "search fixture_ready corpus={corpus} bytes={} marker_stride_MiB={marker_stride} warm",
        mib << 20
    );
    let started = Instant::now();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect_body("SEEK_TOKEN", Duration::from_secs(120));
    let first_text = started.elapsed();
    process.expect_with_timeout("Ready", Duration::from_secs(120));
    let ready = started.elapsed();
    let pid = process.editor_pid();
    let rss = || {
        let output = Command::new("ps")
            .args(["-o", "rss=", "-p", &pid.as_raw().to_string()])
            .output()
            .unwrap();
        String::from_utf8(output.stdout)
            .unwrap()
            .trim()
            .parse::<u64>()
            .unwrap()
    };
    let mut peak_rss = rss();
    process.send(b"\x06SEEK_TOKEN\r");
    let scan_started = Instant::now();
    process.expect_with_timeout("exact match differs", Duration::from_secs(120));
    let screen = process.parser.screen().contents();
    assert!(has_exact_count(&screen, "matches"), "{screen}");
    let scan = scan_started.elapsed();
    process.send(b"\x06\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f");
    process.send(if corpus == "ordinary" { b"0\r" } else { b"x\r" });
    process.send(b"\x1b[17~"); // F6 returns to the live document.
    let mut latency = Vec::new();
    for count in 1..=40 {
        let event = Instant::now();
        process.send(b"Z");
        process.expect_body(&"Z".repeat(count), support::timeout());
        latency.push(event.elapsed().as_secs_f64() * 1000.0);
        peak_rss = peak_rss.max(rss());
    }
    let cancel_started = Instant::now();
    process.send(b"\x1b");
    let cancel_deadline = Instant::now() + Duration::from_secs(30);
    let cancellation_observed = loop {
        process.drain();
        let screen = process.parser.screen().contents();
        if screen.contains("Cancelled") {
            break true;
        }
        if !screen.contains("Find:") {
            break false;
        }
        assert!(
            Instant::now() < cancel_deadline,
            "cancel did not settle: {screen}"
        );
        thread::sleep(Duration::from_millis(1));
    };
    let cancellation = cancel_started.elapsed();
    process.send(b"\x08\x7fSEEK_TOKEN\tFOUND_DONE");
    process.click_label("[Replace All]", 1);
    process.expect("Replace all — confirm scope");
    let replace_started = Instant::now();
    process.send(b"\t\r");
    process.expect_with_timeout(
        &format!("{matches} occurrences processed"),
        Duration::from_secs(180),
    );
    let screen = process.parser.screen().contents();
    assert!(
        has_exact_count(&screen, "occurrences processed"),
        "{screen}"
    );
    let replacement = replace_started.elapsed();
    peak_rss = peak_rss.max(rss());
    process.send(b"\x1b");
    process.expect_absent("Options");
    let save_started = Instant::now();
    process.send(b"\x13");
    // Guarded Save rereads both the destination and the private captured revision.
    // Allow proportionally more time to verify a published larger-than-RAM file.
    let save_timeout = Duration::from_secs(120.max(mib.div_ceil(1024) * 60));
    process.expect_with_timeout("Saved", save_timeout);
    let saved = save_started.elapsed();
    process.send(b"\x1a");
    process.expect_body("SEEK_TOKEN", support::timeout());
    process.send(b"\x11");
    process.expect("Unsaved changes");
    process.send(b"\t\t\r");
    assert!(process.wait().success());
    process.assert_restored();
    process.report_peak_rss();
    let file = File::open(&path).unwrap();
    assert_eq!(file.metadata().unwrap().len(), (mib << 20) + 40);
    let mut reader = io::BufReader::new(file);
    let mut actual = vec![0; chunk.len()];
    check_saved_chunk(&mut reader, &mut actual, &[b'Z'; 40]);
    marked[..10].copy_from_slice(b"FOUND_DONE");
    for index in 0..mib {
        let block = if index.is_multiple_of(marker_stride) {
            &marked
        } else {
            &chunk
        };
        check_saved_chunk(&mut reader, &mut actual, block);
    }
    assert_eq!(reader.read(&mut actual).unwrap(), 0);
    latency.sort_by(f64::total_cmp);
    eprintln!(
        "search_ui corpus={corpus} MiB={mib} first_text_ms={:.3} ready_ms={:.3} full_scan_ms={:.3} replace_ms={:.3} save_ms={:.3} cancellation_observed={cancellation_observed} cancellation_ms={:.3} input_p50_ms={:.3} input_p95_ms={:.3} input_max_ms={:.3} sampled_peak_RSS_KiB={peak_rss}",
        first_text.as_secs_f64() * 1000.0,
        ready.as_secs_f64() * 1000.0,
        scan.as_secs_f64() * 1000.0,
        replacement.as_secs_f64() * 1000.0,
        saved.as_secs_f64() * 1000.0,
        cancellation.as_secs_f64() * 1000.0,
        latency[20],
        latency[38],
        latency[39]
    );
}

/// Pasted path data and immediately following typing/Enter stay in order off the UI thread.
#[test]
fn pasted_save_as_path_and_immediate_submit() {
    let directory = tempfile::tempdir().unwrap();
    let stem = directory.path().join("pasted destination");
    let destination = directory.path().join("pasted destination.txt");
    let mut process = PtyChild::editor();
    process.expect("Ready");
    process.send("emoji 👩\n".as_bytes());
    process.send(b"\x13");
    process.expect("Save As (new path)");
    process.send(b"\x1b[200~");
    process.send(stem.as_os_str().as_encoded_bytes());
    process.send(b"\x1b[201~.txt\r");
    process.expect_status("Saved");
    assert_eq!(
        std::fs::read(&destination).unwrap(),
        "emoji 👩\n".as_bytes()
    );
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A rapid multiline drag, copy and paste preserves ordering without waiting between mouse events.
#[test]
fn text_mouse_drag_copy_paste_round_trip() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("mouse.txt");
    let original = "abc界def\n0123456789\nlast";
    std::fs::write(&path, original).unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect("Ready");
    // The status can come first. A drag needs text on the screen.
    process.expect("0123456789");
    process.send(b"\x1b[<0;7;3M\x1b[<32;8;4M\x1b[<0;9;4m\x03\x1b[1;5F\r\x16\x13");
    let expected = format!("{original}\nc界def\n0123");
    let deadline = support::deadline();
    while std::fs::read(&path).unwrap() != expected.as_bytes() {
        process.drain();
        assert!(
            Instant::now() < deadline,
            "saved {:?}, transcript {}",
            std::fs::read_to_string(&path).unwrap(),
            String::from_utf8_lossy(&process.output)
        );
        thread::sleep(Duration::from_millis(5));
    }
    process.expect_status("Saved");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Double and triple clicks round-trip exact bytes through the normal copy command.
#[test]
fn mouse_clicks_copy_words_and_logical_lines() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("mouse.txt");
    let first = "  (my-file_name), other  ";
    let second = "\t界e\u{301} next  ";
    let last = "  final  ";
    std::fs::write(&path, format!("{first}\n{second}\r\n\n{last}")).unwrap();
    let mut process = mouse_copy_editor(&directory, &[&path]);
    process.expect_status("Ln 1, Col 1");
    let (row, column) = process.label_position("my-file_name");
    for cell in column..column + "my-file_name".len() {
        mouse_clicks(&mut process, cell, row, 0, 2);
        expect_mouse_copy(&mut process, "my-file_name");
    }
    mouse_clicks(&mut process, column, row, 0, 3);
    expect_mouse_copy(&mut process, first);
    process.click_label("other", 2);
    expect_mouse_copy(&mut process, "other");
    for separator in [column - 1, column + "my-file_name".len() + 2] {
        mouse_clicks(&mut process, separator, row, 0, 2);
        expect_mouse_copy(&mut process, "");
        process.click_label("other", 2);
        expect_mouse_copy(&mut process, "other");
    }
    let (_, column) = process.label_position("界");
    for cell in column..=column + 2 {
        mouse_clicks(&mut process, cell, row + 1, 0, 2);
        expect_mouse_copy(&mut process, "界e\u{301}");
    }
    process.click_label("next", 2);
    expect_mouse_copy(&mut process, "next");
    process.click_label("next", 3);
    expect_mouse_copy(&mut process, second);
    mouse_clicks(&mut process, 1 + DOCUMENT_GUTTER as usize, row + 2, 0, 3);
    expect_mouse_copy(&mut process, "");
    process.click_label("final", 3);
    expect_mouse_copy(&mut process, last);
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A different cell, a drag, or a tab switch must interrupt completed clicks.
#[test]
fn mouse_click_sequence_is_local_to_the_cell_and_document() {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first.txt");
    let other = directory.path().join("other.txt");
    std::fs::write(&first, "alpha bravo").unwrap();
    std::fs::write(&other, "cider delta").unwrap();
    let mut process = mouse_copy_editor(&directory, &[&first, &other]);
    process.expect_active_tab("first.txt");
    process.expect_body("alpha bravo", support::timeout());
    process.expect("other.txt ×");
    process.expect_absent("… other.txt");
    process.expect_absent("↓ other.txt");
    process.expect_status("Ready");

    // Text starts after the 4-cell line-number gutter.
    process.send(b"\x1b[<0;5;3M\x1b[<0;5;3m\x1b[<0;6;3M\x1b[<0;6;3m\x03");
    process.expect_status("No selection");
    process.expect_status("Ln 1, Col 2");
    process.click_label("alpha", 2);
    expect_mouse_copy(&mut process, "alpha");
    process.send(b"\x1b[<0;6;3M\x1b[<0;6;3m\x1b[<0;6;3M\x1b[<32;7;3M\x1b[<32;6;3M\x1b[<0;6;3m\x1b[<0;6;3M\x1b[<0;6;3m\x03");
    process.expect_status("No selection");
    process.expect_status("Ln 1, Col 2");

    process.click_label("alpha", 2);
    expect_mouse_copy(&mut process, "alpha");
    process.click_label("alpha", 1);
    process.click_label("other.txt", 1);
    process.expect_active_tab("other.txt");
    process.expect_body("cider delta", support::timeout());
    process.expect_status("Ready");
    process.click_label("cider", 1);
    expect_mouse_copy(&mut process, "");
    process.click_label("cider", 2);
    expect_mouse_copy(&mut process, "cider");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Wheel paging must preserve the original anchor through successive Shift-clicks.
#[test]
fn mouse_shift_click_copies_offscreen_ranges_in_both_directions() {
    check_mouse_copy_of_offscreen_ranges(4);
}

/// Alt-click serves as the endpoint when the terminal reserves Shift-click.
#[test]
fn mouse_alt_click_copies_offscreen_ranges_in_both_directions() {
    check_mouse_copy_of_offscreen_ranges(8);
}

/// Verify the initial range and the endpoint adjustment for each modifier.
fn check_mouse_copy_of_offscreen_ranges(button: u8) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("pages.txt");
    let lines: Vec<_> = (0..120)
        .map(|row| format!("row {row:03} abc\r\n"))
        .collect();
    let content = lines.concat();
    let offset = |row: usize, column: usize| row * lines[0].len() + column;
    std::fs::write(&path, &content).unwrap();
    let mut process = mouse_copy_editor(&directory, &[&path]);
    process.expect_status("Ln 1, Col 1");
    process.click_label("003", 1);
    process.expect_status("Ln 4, Col 5");
    // 30 notches of 3 rows settle with row 090 at the top.
    process.send(b"\x1b[<65;1;3M".repeat(30).as_slice());
    process.expect_top_row(" 91 row 090");
    let (row, column) = process.label_position("093");
    process.expect_status("Ln 4, Col 5");
    mouse_clicks(&mut process, column + 2, row, button, 1);
    expect_mouse_copy(&mut process, &content[offset(3, 4)..offset(93, 6)]);
    mouse_clicks(&mut process, column + 1, row + 1, button, 1);
    expect_mouse_copy(&mut process, &content[offset(3, 4)..offset(94, 5)]);

    mouse_clicks(&mut process, column + 2, row, 0, 1);
    process.expect_status("Ln 94, Col 7");
    process.send(b"\x1b[<64;1;3M".repeat(30).as_slice());
    process.expect_top_row("  1 row 000");
    let (row, column) = process.label_position("003");
    process.expect_status("Ln 94, Col 7");
    mouse_clicks(&mut process, column, row, button, 1);
    expect_mouse_copy(&mut process, &content[offset(3, 4)..offset(93, 6)]);
    mouse_clicks(&mut process, column + 1, row - 1, button, 1);
    expect_mouse_copy(&mut process, &content[offset(2, 5)..offset(93, 6)]);
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Enable clipboard frames in an isolated PTY so the exact copied bytes are observable.
fn mouse_copy_editor(directory: &tempfile::TempDir, paths: &[&std::path::Path]) -> PtyChild {
    let config = directory.path().join("ede");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("config.toml"),
        "[clipboard]\ncopy_to_system = true\n",
    )
    .unwrap();
    PtyChild::editor_with_options(
        Some("xterm-256color"),
        paths,
        None,
        Some(directory.path()),
        None,
    )
}

/// Send complete clicks together to avoid depending on delays between test actions.
/// Show the Recovery section of an open Settings pane and focus its first row.
///
/// Settings opens on Editor. `label` is the section selector as drawn: `[Rec]`
/// in the compact header or `[Recovery]` in the sidebar.
fn show_recovery(process: &mut PtyChild, label: &str) {
    process.click_label(label, 1);
    process.expect("Checkpoint interval");
    // Down leaves the compact header for the rows; Right leaves the sidebar.
    process.send(if label == "[Rec]" {
        b"\x1b[B"
    } else {
        b"\x1b[C"
    });
}

fn mouse_clicks(process: &mut PtyChild, column: usize, row: usize, button: u8, count: usize) {
    let click = format!("\x1b[<{button};{column};{row}M\x1b[<{button};{column};{row}m");
    process.send(click.repeat(count).as_bytes());
}

/// Compare the whole clipboard frame, including whitespace and line-ending bytes.
fn expect_mouse_copy(process: &mut PtyChild, expected: &str) {
    use base64::{Engine, engine::general_purpose::STANDARD};

    process.reset_output();
    process.send(b"\x03");
    if expected.is_empty() {
        process.expect_status("No selection");
    } else {
        process.expect_raw(&format!("\x1b]52;c;{}\x1b\\", STANDARD.encode(expected)));
        process.expect_status("Terminal copy sent | unconfirmed");
    }
}

/// Save As refuses an existing destination and offers a new path without dropping the buffer.
#[test]
fn save_as_existing_destination_retains_both_contents() {
    let directory = tempfile::tempdir().unwrap();
    let existing = directory.path().join("existing");
    let fresh = directory.path().join("fresh");
    std::fs::write(&existing, b"external").unwrap();
    let mut process = PtyChild::editor();
    process.expect("Ready");
    process.send(b"mine\x13");
    process.expect("Save As (new path)");
    process.send(existing.as_os_str().as_encoded_bytes());
    process.send(b"\r");
    process.expect("Destination exists");
    assert_eq!(std::fs::read(&existing).unwrap(), b"external");
    process.send(b"\x01");
    process.send(fresh.as_os_str().as_encoded_bytes());
    process.send(b"\r");
    process.expect_status("Saved");
    assert_eq!(std::fs::read(fresh).unwrap(), b"mine");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Separate ingress RSS from document-cache RSS while paste size grows, using fixed input chunks.
#[test]
#[ignore = "paste memory benchmark: run explicitly with EDE_PASTE_MIB"]
fn large_paste_memory_benchmark() {
    let mib: u64 = std::env::var("EDE_PASTE_MIB")
        .unwrap_or_else(|_| "64".into())
        .parse()
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("paste");
    let mut process = PtyChild::editor();
    process.expect("Ready");
    let pid = process.editor_pid();
    let rss = || {
        let output = Command::new("ps")
            .args(["-o", "rss=", "-p", &pid.as_raw().to_string()])
            .output()
            .unwrap();
        String::from_utf8(output.stdout)
            .unwrap()
            .trim()
            .parse::<u64>()
            .unwrap()
    };
    let baseline = rss();
    let mut ingress_rss = baseline;
    let chunk = vec![b'p'; 64 << 10];
    let started = Instant::now();
    process.send(b"\x1b[200~");
    for index in 0..mib * 16 {
        process.send(&chunk);
        if index.is_multiple_of(128) {
            ingress_rss = ingress_rss.max(rss());
        }
    }
    ingress_rss = ingress_rss.max(rss());
    process.send(b"PASTE_END\x1b[201~");
    process.expect_body("PASTE_END", Duration::from_secs(120));
    let ready_rss = rss();
    process.send(b"\x13");
    process.expect("Save As (new path)");
    process.send(path.as_os_str().as_encoded_bytes());
    process.send(b"\r");
    process.expect_with_timeout("Saved", Duration::from_secs(120));
    assert_eq!(std::fs::metadata(&path).unwrap().len(), mib * (1 << 20) + 9);
    eprintln!(
        "paste_MiB={mib} baseline_RSS_KiB={baseline} sampled_ingress_max_RSS_KiB={ingress_rss} document_ready_RSS_KiB={ready_rss} receive_render_save_ms={:.3}",
        started.elapsed().as_secs_f64() * 1000.0
    );
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
    process.report_peak_rss();
}

/// A socket owned by the test, with no access to the user's tmux sessions.
struct TmuxServer(std::path::PathBuf);

impl TmuxServer {
    /// Build a tmux command for this isolated server.
    ///
    /// tmux only treats clients and panes as UTF-8 under a UTF-8 locale. A
    /// runner with an unset or `C` locale draws wide characters as `_` and box
    /// lines as ACS letters, so text assertions would fail for reasons
    /// unrelated to the editor. Supply `C.UTF-8` only when the inherited
    /// locale is not UTF-8, keeping a developer's own UTF-8 locale untouched.
    fn command(&self) -> Command {
        let mut command = Command::new("tmux");
        if !inherited_locale_is_utf8() {
            command.env("LC_ALL", "C.UTF-8");
        }
        command
            .arg("-S")
            .arg(&self.0)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE");
        command
    }

    fn attach(&self, session: &str) -> PtyChild {
        self.attach_with(session, &[])
    }

    fn attach_with(&self, session: &str, flags: &[&str]) -> PtyChild {
        let mut command = self.command();
        command
            .args(["-T", "clipboard", "attach-session", "-t", session])
            .args(flags);
        PtyChild::spawn(command)
    }

    fn run(&self, args: &[&str]) -> Vec<u8> {
        let result = self.command().args(args).output().unwrap();
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        result.stdout
    }

    fn editor(&self, root: &std::path::Path, session: &str, args: &[&str]) -> Command {
        let mut command = self.command();
        command
            .arg("-f")
            .arg(root.join("tmux.conf"))
            .args([
                "new-session",
                "-ds",
                session,
                "--",
                env!("CARGO_BIN_EXE_ede"),
            ])
            .args(args)
            .arg(root.join("document"))
            .env("EDE_STATE_DIR", root.join(session))
            .env("XDG_CONFIG_HOME", root);
        command
    }
}

/// Whether the effective `LC_CTYPE` from the environment names a UTF-8 codeset.
fn inherited_locale_is_utf8() -> bool {
    ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
        .is_some_and(|locale| {
            let locale = locale.to_ascii_lowercase();
            locale.contains("utf-8") || locale.contains("utf8")
        })
}

impl Drop for TmuxServer {
    fn drop(&mut self) {
        let _ = self
            .command()
            .arg("kill-server")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// A drag from `c` on line 1 to after `3` on line 2; text starts after the
/// 4-cell line-number gutter.
const TMUX_MOUSE_COPY: &[u8] = b"\x1b[<0;7;3M\x1b[<32;8;4M\x1b[<0;9;4m\x03";
const TMUX_DOCUMENT: &str = "abc界def\n0123456789\nlast";
const TMUX_SELECTION: &str = "c界def\n0123";

fn tmux_clipboard_fixture() -> (tempfile::TempDir, TmuxServer) {
    let directory = tempfile::tempdir().unwrap();
    let server = TmuxServer(directory.path().join("tmux,test.sock"));
    std::fs::write(directory.path().join("document"), TMUX_DOCUMENT).unwrap();
    std::fs::write(
        directory.path().join("tmux.conf"),
        "set -s set-clipboard external\nset -g status off\nset -g mouse on\n",
    )
    .unwrap();
    (directory, server)
}

/// A tmux server with the editor attached in one client, and a second client
/// attached to an unrelated session. The editor's tmux buffer history holds one
/// earlier buffer.
fn tmux_mouse_copy_fixture() -> (tempfile::TempDir, TmuxServer, PtyChild, PtyChild) {
    let (directory, server) = tmux_clipboard_fixture();
    assert!(
        server
            .editor(directory.path(), "editor", &[])
            .status()
            .unwrap()
            .success()
    );
    let mut client = server.attach("editor");
    client.expect_status("Ready");
    server.run(&[
        "new-session",
        "-ds",
        "other",
        "--",
        "sh",
        "-c",
        "printf unrelated-client; exec sleep 60",
    ]);
    let mut other = server.attach("other");
    other.expect("unrelated-client");
    server.run(&["set-buffer", "previous tmux buffer"]);
    (directory, server, client, other)
}

/// tmux forwards the Alt-click endpoint gesture to the editor, whose copy then
/// reaches the attached client. (tmux 3.4 on Linux does not deliver the press,
/// so CI skips this test; the other copy paths are in
/// `tmux_mouse_copy_modes_and_client_limits`.)
#[test]
#[ignore = "requires tmux 3.4 or later"]
fn tmux_mouse_copy_reaches_attached_client() {
    use base64::Engine;

    let (_directory, _server, mut client, _other) = tmux_mouse_copy_fixture();
    let payload = base64::engine::general_purpose::STANDARD.encode(TMUX_SELECTION);
    client.reset_output();
    // Text starts after the 4-cell line-number gutter: column 7 is `c`.
    client.send(b"\x1b[<0;7;3M\x1b[<0;7;3m\x1b[<8;9;4M\x1b[<8;9;4m\x03");
    client.expect_raw(&format!(";{payload}\x07"));
    client.expect_status("Terminal copy sent | unconfirmed");
}

/// Observe the decoded editor selection on the attached client's PTY, outside
/// tmux, in each `set-clipboard` mode: `external` and `on` deliver to this
/// client only and leave tmux buffer history alone; Cut goes the same way;
/// a second client on the same session makes the default refuse; `off`
/// keeps the copy in ede.
#[test]
#[ignore = "requires tmux 3.4 or later"]
fn tmux_mouse_copy_modes_and_client_limits() {
    use base64::Engine;

    let (directory, server, mut client, mut other) = tmux_mouse_copy_fixture();
    let buffers = || server.run(&["list-buffers", "-F", "#{buffer_name}|#{buffer_sample}"]);
    let previous = buffers();
    let payload = base64::engine::general_purpose::STANDARD.encode(TMUX_SELECTION);

    for mode in ["external", "on"] {
        server.run(&["set-option", "-s", "set-clipboard", mode]);
        client.reset_output();
        client.send(TMUX_MOUSE_COPY);
        client.expect_raw(&format!(";{payload}\x07"));
        assert_has_osc52(&mut client, true);
        assert_has_osc52(&mut other, false);
        if mode == "external" {
            client.expect_status("Terminal copy sent | unconfirmed");
            assert_eq!(
                buffers(),
                previous,
                "external copy changed tmux buffer history"
            );
            client.reset_output();
            client.send(b"\x18");
            client.expect_raw(&format!(";{payload}\x07"));
            client.expect_body("ab456789", support::timeout());
            client.send(b"\x16");
            client.expect_body("abc界def", support::timeout());
        }
    }

    server.run(&["set-option", "-s", "set-clipboard", "external"]);
    let mut mirror = server.attach("editor");
    mirror.expect_status("Terminal copy sent | unconfirmed");
    client.reset_output();
    client.send(TMUX_MOUSE_COPY);
    client.expect_status("Copied internally | 2 tmux clients");
    assert_has_osc52(&mut client, false);
    assert_has_osc52(&mut mirror, false);
    mirror.send(b"\x02d");
    assert!(mirror.wait().success());

    server.run(&["set-option", "-s", "set-clipboard", "off"]);
    client.reset_output();
    client.send(TMUX_MOUSE_COPY);
    client.send(b"\x1b[1;5F\r\x16\x13");
    client.expect_status("Saved");
    assert_eq!(
        std::fs::read_to_string(directory.path().join("document")).unwrap(),
        format!("{TMUX_DOCUMENT}\n{TMUX_SELECTION}")
    );
    assert_has_osc52(&mut client, false);
}

/// Copy and Cut reach both eligible clients and exclude a read-only client.
#[test]
#[ignore = "requires tmux 3.4 or later"]
fn tmux_clipboard_opt_in_targets_only_eligible_clients() {
    use base64::{Engine, engine::general_purpose::STANDARD};

    let (directory, server) = tmux_clipboard_fixture();
    std::fs::create_dir(directory.path().join("ede")).unwrap();
    std::fs::write(
        directory.path().join("ede/config.toml"),
        "[clipboard]\ntmux_copy_all = true\n",
    )
    .unwrap();
    assert!(
        server
            .editor(directory.path(), "editor", &[])
            .status()
            .unwrap()
            .success()
    );
    let mut first = server.attach("editor");
    first.expect_status("Ready");
    let mut second = server.attach("editor");
    let mut read_only = server.attach_with("editor", &["-r"]);
    for client in [&mut second, &mut read_only] {
        client.expect_status("Ready");
    }
    let flags = server.run(&["list-clients", "-F", "#{client_readonly}|#{client_flags}"]);
    let flags = String::from_utf8_lossy(&flags);
    assert!(flags.lines().any(|line| line.starts_with("1|")), "{flags}");
    let payload = STANDARD.encode(TMUX_SELECTION);
    for keys in [TMUX_MOUSE_COPY, b"\x18".as_slice()] {
        for client in [&mut first, &mut second, &mut read_only] {
            client.reset_output();
        }
        first.send(keys);
        for client in [&mut first, &mut second] {
            client.expect_raw(&format!(";{payload}\x07"));
            assert_has_osc52(client, true);
        }
        assert_has_osc52(&mut read_only, false);
    }
    first.send(b"\x1a");
    first.expect_body("abc界def", support::timeout());
}

/// An opt-out selected after the probe must still prevent the server clipboard write.
#[test]
#[ignore = "requires tmux 3.4 or later"]
fn tmux_clipboard_rechecks_policy_after_probe() {
    let (directory, server) = tmux_clipboard_fixture();
    let mut editor = server.editor(directory.path(), "editor", &[]);
    wrap_tmux(
        &mut editor,
        directory.path(),
        r#"if [ "$3" = if-shell ]; then
    "$EDE_TEST_REAL_TMUX" "$1" "$2" set-option -s set-clipboard off
fi"#,
    );
    assert!(status_of_fresh_script(&mut editor).success());
    let mut client = server.attach("editor");
    client.expect_status("Ready");
    client.reset_output();
    client.send(TMUX_MOUSE_COPY);
    let deadline = support::deadline();
    let status = loop {
        client.drain();
        let status = client.parser.screen().rows(0, ALL_COLUMNS).last().unwrap();
        if status.contains("tmux clipboard target changed") || status.contains("Terminal copy sent")
        {
            break status;
        }
        assert!(Instant::now() < deadline, "copy did not complete: {status}");
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(
        server.run(&["show-options", "-sv", "set-clipboard"]),
        b"off\n"
    );
    assert_has_osc52(&mut client, false);
    assert!(status.contains("tmux clipboard target changed"), "{status}");
}

/// Install a wrapper only in the editor process.
fn wrap_tmux(editor: &mut Command, directory: &std::path::Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;

    let original_path = std::env::var_os("PATH").unwrap();
    let real_tmux = std::env::split_paths(&original_path)
        .map(|path| path.join("tmux"))
        .find(|path| path.is_file())
        .unwrap();
    let path = std::env::join_paths(
        std::iter::once(directory.to_owned()).chain(std::env::split_paths(&original_path)),
    )
    .unwrap();
    let wrapper = directory.join("tmux");
    std::fs::write(
        &wrapper,
        format!("#!/bin/sh\nset -eu\n{script}\nexec \"$EDE_TEST_REAL_TMUX\" \"$@\"\n"),
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    editor
        .env("PATH", path)
        .env("EDE_TEST_REAL_TMUX", real_tmux);
}

/// Run a command whose program is a script written moments ago.
///
/// Tests run on several threads. While another thread is between `fork` and
/// `exec`, its child still holds every descriptor this process has open,
/// including one a thread was writing a script through a moment before. On
/// Linux, executing a file that any process holds open for writing fails
/// with `ETXTBSY` ("Text file busy"). The window closes as soon as that
/// child reaches `exec`, so the spawn is retried, for that error only, within
/// the shared test deadline.
#[track_caller]
fn status_of_fresh_script(command: &mut Command) -> ExitStatus {
    let deadline = support::deadline();
    loop {
        match command.status() {
            Ok(status) => return status,
            Err(error)
                if error.kind() == io::ErrorKind::ExecutableFileBusy
                    && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(2));
            }
            Err(error) => panic!("could not run {command:?}: {error}"),
        }
    }
}

/// A script that another process still holds open for writing cannot be
/// executed on Linux; [`status_of_fresh_script`] waits for the writer to go.
#[cfg(target_os = "linux")]
#[test]
fn a_fresh_script_runs_once_its_writer_is_gone() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    let script = directory.path().join("script");
    std::fs::write(&script, "#!/bin/sh\nexit 7\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    // Stand in for the forked child of another test thread: a descriptor
    // open for writing, released a little later.
    let writer = std::fs::OpenOptions::new()
        .write(true)
        .open(&script)
        .unwrap();
    let busy = Command::new(&script).status().unwrap_err();
    assert_eq!(busy.kind(), io::ErrorKind::ExecutableFileBusy, "{busy}");
    let release = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        drop(writer);
    });
    let status = status_of_fresh_script(&mut Command::new(&script));
    release.join().unwrap();
    assert_eq!(status.code(), Some(7));
}

/// Change the target's active pane immediately before tmux evaluates the handoff.
#[test]
#[ignore = "requires tmux 3.4 or later"]
fn tmux_clipboard_skips_a_client_that_switches_sessions() {
    use base64::{Engine, engine::general_purpose::STANDARD};

    let (directory, server) = tmux_clipboard_fixture();
    std::fs::create_dir(directory.path().join("ede")).unwrap();
    std::fs::write(
        directory.path().join("ede/config.toml"),
        "[clipboard]\ntmux_copy_all = true\n",
    )
    .unwrap();
    let target = directory.path().join("switch-client");
    let mut editor = server.editor(directory.path(), "editor", &[]);
    editor.env("EDE_TEST_SWITCH_CLIENT", &target);
    wrap_tmux(
        &mut editor,
        directory.path(),
        r#"if [ "$3" = if-shell ]; then
    expected=$(cat "$EDE_TEST_SWITCH_CLIENT")
    if [ "$6" = "$expected:" ]; then
        "$EDE_TEST_REAL_TMUX" "$1" "$2" switch-client -c "$expected" -t other
    fi
fi"#,
    );
    assert!(status_of_fresh_script(&mut editor).success());
    server.run(&[
        "new-session",
        "-ds",
        "other",
        "--",
        "sh",
        "-c",
        "exec sleep 60",
    ]);
    let mut first = server.attach("editor");
    first.expect_status("Ready");
    let mut second = server.attach("editor");
    second.expect_status("Ready");
    let clients = server.run(&["list-clients", "-F", "#{client_tty}"]);
    let tty = std::str::from_utf8(&clients)
        .unwrap()
        .lines()
        .nth(1)
        .unwrap();
    std::fs::write(target, tty).unwrap();
    first.reset_output();
    second.reset_output();
    first.send(TMUX_MOUSE_COPY);
    first.expect_raw(&format!(";{}\x07", STANDARD.encode(TMUX_SELECTION)));
    first.expect_status("tmux sent 1/2");
    assert_has_osc52(&mut second, false);
    assert_eq!(
        server.run(&["list-clients", "-t", "other", "-F", "#{client_tty}"]),
        format!("{tty}\n").as_bytes()
    );
}

/// The configured timeout bounds the targeted handoff.
#[test]
#[ignore = "requires tmux 3.4 or later"]
fn tmux_clipboard_uses_configured_timeout() {
    let (directory, server) = tmux_clipboard_fixture();
    std::fs::create_dir(directory.path().join("ede")).unwrap();
    std::fs::write(
        directory.path().join("ede/config.toml"),
        "[clipboard]\ntmux_timeout = 50\ntmux_timeout_unit = 'ms'\n",
    )
    .unwrap();
    let mut editor = server.editor(directory.path(), "editor", &[]);
    wrap_tmux(
        &mut editor,
        directory.path(),
        r#"if [ "$3" = if-shell ]; then
    exec sleep 1
fi"#,
    );
    assert!(status_of_fresh_script(&mut editor).success());
    let mut client = server.attach("editor");
    client.expect_status("Ready");
    client.reset_output();
    client.send(TMUX_MOUSE_COPY);
    client.expect_status("Copied internally | tmux timed out");
    assert_has_osc52(&mut client, false);
}

/// Internal preference and safe mode both retain the mouse selection without a tmux write.
#[test]
#[ignore = "requires tmux 3.4 or later"]
fn tmux_clipboard_respects_private_editor_modes() {
    let (directory, server) = tmux_clipboard_fixture();
    let config = directory.path().join("ede");
    std::fs::create_dir(&config).unwrap();
    let config = config.join("config.toml");
    for (session, args, settings) in [
        ("private", &[][..], "[clipboard]\nmode = \"internal\"\n"),
        (
            "safe",
            &["--safe-config"][..],
            "[clipboard]\nmode = \"both\"\n",
        ),
    ] {
        std::fs::write(&config, settings).unwrap();
        assert!(
            server
                .editor(directory.path(), session, args)
                .status()
                .unwrap()
                .success()
        );
        let mut client = server.attach(session);
        client.expect_status("Ready");
        client.reset_output();
        client.send(TMUX_MOUSE_COPY);
        client.expect_status("Copied internally");
        client.send(b"\x1b[1;5F\rlocal:\x16");
        client.expect_body("local:c界def", support::timeout());
        assert_has_osc52(&mut client, false);
        client.send(b"\x02d");
        assert!(client.wait().success());
    }
}

/// Detect a clipboard write in the captured client output, without examining its pasteboard.
fn assert_has_osc52(client: &mut PtyChild, expected: bool) {
    client.drain();
    assert_eq!(
        client.output.windows(5).any(|bytes| bytes == b"\x1b]52;"),
        expected
    );
}

/// Isolated tmux acceptance: portable editing/clipboard/paste, guarded saves and real job control.
#[test]
#[ignore = "requires local tmux: run explicitly with an isolated socket"]
fn isolated_tmux_editing_and_suspend_smoke() {
    use std::path::Path;
    /// Quote fixture paths as one shell argument without interpreting embedded shell syntax.
    fn quote(path: &Path) -> String {
        format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
    }
    /// Darwin may set transient PENDIN while returning to its interactive shell.
    fn cooked(file: &File) -> Termios {
        let mut attributes = termios::tcgetattr(file).unwrap();
        attributes.local_flags.remove(termios::LocalFlags::PENDIN);
        attributes
    }
    /// Wait for the interactive shell to finish restoring its own line-editing mode.
    fn restored(pane: &File, original: &Termios) {
        let deadline = support::deadline();
        loop {
            let actual = cooked(pane);
            if actual == *original {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "shell attributes did not settle: {actual:?} != {original:?}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let server = TmuxServer(directory.path().join("tmux.sock"));
    let path = directory.path().join("document");
    std::fs::write(&path, b"first\nsecond").unwrap();
    let mut command = Command::new("tmux");
    command
        .arg("-S")
        .arg(&server.0)
        .args([
            "-f",
            "/dev/null",
            "new-session",
            "-s",
            "ede-stage3",
            "--",
            "/bin/sh",
            "-i",
        ])
        .env_remove("TMUX")
        .env_remove("TMUX_PANE");
    let mut process = PtyChild::spawn(command);
    process.expect("EDE_TEST_PROMPT>");
    let tty = Command::new("tmux")
        .arg("-S")
        .arg(&server.0)
        .args(["list-panes", "-F", "#{pane_tty}"])
        .output()
        .unwrap();
    assert!(tty.status.success());
    let tty = String::from_utf8(tty.stdout).unwrap();
    let pane = File::open(tty.trim()).unwrap();
    let original = cooked(&pane);
    process.send(
        format!(
            "{} {}\n",
            quote(Path::new(env!("CARGO_BIN_EXE_ede"))),
            quote(&path)
        )
        .as_bytes(),
    );
    process.expect("Ready");
    process.send(b"X");
    process.expect("Xfirst");
    process.send(b"\x13");
    process.expect("Saved");
    assert_eq!(std::fs::read(&path).unwrap(), b"Xfirst\nsecond");
    process.send(b"\x01\x03\x1b[1;5F\r\x16I");
    process.expect("secondI");
    process.send(b"\x1b[200~-external\n\x11TAIL\x1b[201~");
    process.expect("TAIL");
    process.send(b"\x13");
    process.expect("Saved");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"Xfirst\nsecond\nXfirst\nsecondI-external\n\x11TAIL"
    );
    // Exercise the client's actual SGR mouse forwarding, including a release
    // position later than the last drag event, through the isolated tmux server.
    process.send(b"\x1b[1;5H");
    process.expect("Ln 1, Col 1");
    process.send(b"\x1b[<0;5;3M\x1b[<32;6;3M\x1b[<0;7;3m\x03\x1b[1;5F\r\x16\x13");
    process.expect("Saved");
    let expected = b"Xfirst\nsecond\nXfirst\nsecondI-external\n\x11TAIL\nXf";
    let deadline = support::deadline();
    while std::fs::read(&path).unwrap() != expected {
        process.drain();
        assert!(
            Instant::now() < deadline,
            "{}",
            process.parser.screen().contents()
        );
        thread::sleep(Duration::from_millis(5));
    }
    // Pause native capture through the menu and keep it paused through suspend.
    run_action(&mut process, "Settings", 3);
    select_action(&mut process, "Settings", 3);
    process.expect("Mouse capture: paused");
    process.send(b"\x1b");
    let deadline = support::deadline();
    while process
        .parser
        .screen()
        .contents()
        .contains("Mouse capture: paused")
    {
        process.drain();
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    process.send(b"\x16");
    process.expect_body("XfXf", support::timeout());
    process.send(b"\x1a\x13");
    process.expect("Saved");
    process.send(b"\x1bOP");
    process.expect("Cmd aliases require");
    process.send(b"\t\r");
    process.expect("EDE_TEST_PROMPT>");
    restored(&pane, &original);
    // tmux can redraw the old prompt during teardown. Wait for a fresh prompt
    // after the resumed editor exits, with split quoting to exclude command echo.
    process.send(b"fg; editor_status=$?; PS1='EDE_TEST_''EXIT> '\n");
    process.expect("Cmd aliases require");
    process.send(b"\x1b");
    let deadline = support::deadline();
    while process
        .parser
        .screen()
        .contents()
        .contains("Cmd aliases require")
    {
        process.drain();
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    process.send(b"\x11");
    process.expect("EDE_TEST_EXIT>");
    restored(&pane, &original);
    process.send(b"exit \"$editor_status\"\n");
    assert!(process.wait().success());
}

/// A wheel-then-click burst must not reuse the rows above the new viewport.
#[test]
fn wheel_then_click_rejects_obsolete_cell_map() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("wheel.txt");
    let content = "row0\nrow1\nrow2\nrow3\nrow4\n";
    std::fs::write(&path, content).unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect("Ready");
    process.expect("row0");
    process.send(b"\x1b[B");
    process.expect_status("Ln 2, Col 1");
    // Scroll three rows down; click the top content row before a fresh screen is available.
    // Column 5 is the first text cell after the line-number gutter.
    process.send(b"\x1b[<65;1;3M\x1b[<0;5;3M\x1b[<0;5;3m");
    process.send(b"!\x13");
    process.expect_status("Saved");
    let saved = std::fs::read_to_string(path).unwrap();
    assert!(
        saved == "row0\n!row1\nrow2\nrow3\nrow4\n" || saved == "row0\nrow1\nrow2\n!row3\nrow4\n",
        "obsolete cell map changed the row above the viewport: {saved:?}"
    );
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// Replacing selected text with identical bytes still ends the selection.
#[test]
fn identical_replacement_moves_caret_without_history_entry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("one");
    std::fs::write(&path, b"a").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect_status("Ready");
    process.send(b"\x01ab\x13");
    process.expect_status("Saved");
    assert_eq!(std::fs::read(&path).unwrap(), b"ab");
    process.send(b"\x1a\x1a");
    process.expect_body("a", support::timeout());
    process.expect_status("Ln 1, Col 2");
    process.send(b"\x19");
    process.expect_body("ab", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// An open paste can be cancelled without treating Escape or Ctrl+Q bytes as keys.
#[test]
fn cancel_receiving_paste_with_signal() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("paste.txt");
    std::fs::write(&path, b"original").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect_status("Ready");
    process.send(b"\x1b[200~partial\x1b");
    process.expect_status("Receiving paste | kill -USR1");
    kill(process.editor_pid(), Signal::SIGUSR1).unwrap();
    process.expect_status("Cancelling paste");
    process.send(b"\x11discarded\x1b[201~");
    process.expect_status("Paste cancelled");
    process.send(b"\x1b[200~\x1b[27u\x11!\x1b[201~\x13");
    process.expect_status("Saved");
    assert_eq!(std::fs::read(&path).unwrap(), b"\x1b[27u\x11!original");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Probe backwards focus over CSI-u after the terminal advertises support.
#[test]
fn enhanced_shift_tab_moves_dialog_focus() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("focus.txt");
    std::fs::write(&path, b"original").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect_raw("\x1b[?u");
    process.reply(b"\x1b[?1u");
    process.expect_raw("\x1b[>1u");
    process.expect("Ready");
    process.send(b"\x1b[14~");
    process.expect("Save As (new path)");
    process.send(b"\x1b[9;2u\x1b[9;2u\rx");
    process.expect_body("xoriginal", support::timeout());
    process.send(b"\x13");
    process.expect_status("Saved");
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// Select a command through the portable keyboard navigation in Actions.
fn select_action(process: &mut PtyChild, category: &str, row: usize) {
    let index = [
        "File",
        "Edit",
        "Search",
        "Tabs",
        "Highlighting",
        "Streams",
        "Settings",
        "Help",
    ]
    .iter()
    .position(|label| *label == category)
    .unwrap();
    process.send(
        &[
            b"\x1bOQ".as_slice(),
            &b"\x1b[B".repeat(index),
            b"\x1b[C",
            &b"\x1b[B".repeat(row),
        ]
        .concat(),
    );
}

fn run_action(process: &mut PtyChild, category: &str, row: usize) {
    select_action(process, category, row);
    process.send(b"\r");
}

/// Wait for one cell's background color as asynchronous work settles.
fn background_color(process: &mut PtyChild, line: u16, column: u16, color: vt100::Color) {
    let deadline = support::deadline();
    loop {
        process.drain();
        if process
            .parser
            .screen()
            .cell(line, column)
            .unwrap()
            .bgcolor()
            == color
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "waiting for background {color:?} at ({line}, {column}): {}",
            process.parser.screen().contents()
        );
        thread::sleep(Duration::from_millis(5));
    }
}

/// Cells the default line-number gutter takes in a document under 1,000 lines.
const DOCUMENT_GUTTER: u16 = 4;

/// Wait for a document text cell's foreground color. `column` counts text
/// cells: the line-number gutter's cells come first.
fn syntax_color(process: &mut PtyChild, line: u16, column: u16, color: vt100::Color) {
    screen_color(process, line, column + DOCUMENT_GUTTER, color);
}

/// Assert terminal-visible attributes, including repaint as asynchronous work settles.
fn screen_color(process: &mut PtyChild, line: u16, column: u16, color: vt100::Color) {
    let deadline = support::deadline();
    loop {
        process.drain();
        if process
            .parser
            .screen()
            .cell(line, column)
            .unwrap()
            .fgcolor()
            == color
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "waiting for {color:?} at ({line}, {column}): {}",
            process.parser.screen().contents()
        );
        thread::sleep(Duration::from_millis(5));
    }
}

/// Opening files applies each newer bundled language and colors it through the terminal.
#[test]
fn new_syntax_formats_are_detected_and_selectable() {
    let directory = tempfile::tempdir().unwrap();
    for (filename, language, source, row, column, color, picker_up) in [
        (
            "guide.RST",
            "reStructuredText",
            "Section\n=======\n",
            1,
            0,
            13,
            6,
        ),
        (
            "guide.ReSt",
            "reStructuredText",
            "Section\n=======\n",
            1,
            0,
            13,
            6,
        ),
        ("items.CSV", "CSV", "item,42\n", 1, 5, 13, 15),
        ("items.TSV", "TSV", "0\titem\n", 1, 0, 13, 3),
        ("lib.H", "C", "static int x;\n", 1, 0, 14, 18),
        ("Lib.HPP", "C++", "class A {};\n", 1, 0, 14, 17),
        ("widget.Cc", "C++", "class A {};\n", 1, 0, 14, 17),
        ("Main.JAVA", "Java", "class A {}\n", 1, 0, 14, 11),
        ("main.Go", "Go", "package main\n", 1, 0, 14, 14),
    ] {
        let path = directory.path().join(filename);
        std::fs::write(&path, source).unwrap();
        let mut process = PtyChild::editor_with_options(
            Some("xterm-256color"),
            [&path],
            None,
            Some(directory.path()),
            None,
        );
        process.expect_body(
            source.lines().next().unwrap().split('\t').next().unwrap(),
            support::timeout(),
        );
        run_action(&mut process, "Tabs", 2);
        let auto = format!("Language: {language} (Auto)");
        process.expect(&auto);
        process.send(b"\x1b");
        process.expect_absent(&auto);
        syntax_color(&mut process, row + 1, column, vt100::Color::Idx(color));

        run_action(&mut process, "Highlighting", 0);
        process.expect(&format!("Auto ({language})"));
        process.send(b"\x1b[F"); // End selects the last language alphabetically.
        for _ in 0..picker_up {
            process.send(b"\x1b[A");
        }
        process.send(b"\r");
        run_action(&mut process, "Tabs", 2);
        let manual = format!("Language: {language} (Manual)");
        process.expect(&manual);
        process.send(b"\x1b");
        process.expect_absent(&manual);
        process.send(b"\x11");
        assert!(process.wait().success());
        process.assert_restored();
    }
}

/// A1: an extension association moves `.h` headers from C to C++.
#[test]
fn header_association_selects_cpp() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("ede");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("highlighting.toml"),
        "[files.extensions]\nh = 'cpp'\n",
    )
    .unwrap();
    let path = directory.path().join("widget.h");
    std::fs::write(&path, "class Widget {};\n").unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [&path],
        None,
        Some(directory.path()),
        None,
    );
    process.expect_body("class Widget {};", support::timeout());
    run_action(&mut process, "Tabs", 2);
    process.expect("Language: C++ (Auto)");
    process.send(b"\x1b");
    process.expect_absent("Language: C++ (Auto)");
    // `class` is only a keyword in C++. Row 2 is the first body row.
    syntax_color(&mut process, 2, 0, vt100::Color::Idx(14));
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// K06: Safe startup keeps bundled syntax, reports the config path and rejects reload.
#[test]
fn safe_config_uses_bundled_theme_and_queries() {
    // Keep the escaped path on one rendered Help line on both platforms.
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let root = directory.path().join("cfg-\x1b");
    let config = root.join("ede");
    let queries = config.join("queries/rust/highlights.scm");
    std::fs::create_dir_all(queries.parent().unwrap()).unwrap();
    let highlighting = config.join("highlighting.toml");
    let general = config.join("config.toml");
    let theme = concat!(
        "default_theme = 'Custom'\n[themes.Custom]\nbase = 'dark'\n",
        "[themes.Custom.colors]\nkeyword = '#AA1234'\n"
    );
    let query = "(primitive_type) @number";
    let invalid_general = "[keybindings.global\nsave";
    std::fs::write(&highlighting, theme).unwrap();
    std::fs::write(&queries, query).unwrap();
    std::fs::write(&general, invalid_general).unwrap();
    let source = directory.path().join("source.rs");
    let bytes = b"fn example() { let a: u32 = 42; }\n";
    std::fs::write(&source, bytes).unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [std::ffi::OsStr::new("--safe-config"), source.as_os_str()],
        None,
        Some(&root),
        None,
    );
    process.expect_body("fn example()", support::timeout());
    process.expect_status("Safe config");
    syntax_color(&mut process, 2, 0, vt100::Color::Idx(14));
    syntax_color(&mut process, 2, 22, vt100::Color::Idx(11));
    run_action(&mut process, "Settings", 3); // Disable mouse capture.
    process.send(b"\x1bOP");
    process.expect(r"cfg-\u{1b}/ede/config.toml");
    process.send(b"\x1b");
    process.expect_absent("Up/Down scroll help");
    select_action(&mut process, "Highlighting", 2);
    process.expect("Reload Highlighting (disabled)");
    process.send(b"\r\x1b[B");
    process.expect(">Retry Highlighting<");
    process.send(b"\x1b");
    process.expect_absent("Retry Highlighting");
    syntax_color(&mut process, 2, 0, vt100::Color::Idx(14));
    syntax_color(&mut process, 2, 22, vt100::Color::Idx(11));
    process.send(b"X");
    process.expect_body("Xfn example()", support::timeout());
    process.send(b"\x11");
    process.expect("Save your changes before continuing?");
    process.send(b"\x1b[Z\r"); // Discard only via the visible confirmation.
    assert!(process.wait().success());
    process.assert_restored();
    assert_eq!(std::fs::read(source).unwrap(), bytes);
    assert_eq!(std::fs::read_to_string(highlighting).unwrap(), theme);
    assert_eq!(std::fs::read_to_string(queries).unwrap(), query);
    assert_eq!(std::fs::read_to_string(general).unwrap(), invalid_general);
}

/// Custom colors and query captures can address headings and list markers independently.
#[test]
fn markdown_theme_can_override_headings_and_list_markers() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("notes.md");
    let config = directory.path().join("ede");
    let queries = config.join("queries/markdown");
    std::fs::create_dir_all(&queries).unwrap();
    std::fs::write(&path, "# One\n## Two\n\n- Dash\n+ Plus\n\n1. Numbered\n").unwrap();
    let file = config.join("highlighting.toml");
    let base = concat!(
        "default_theme = 'Notes'\n[themes.Notes]\nbase = 'light'\n",
        "[themes.Notes.colors]\nmarkup = '#884411'\nheading_2 = '#225588'\n",
        "punctuation = '#664488'\n",
    );
    std::fs::write(&file, format!("{base}list_marker = '#116633'\n")).unwrap();
    std::fs::write(
        queries.join("highlights.scm"),
        "(list_marker_plus) @heading_2\n",
    )
    .unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [&path],
        None,
        Some(directory.path()),
        None,
    );
    process.expect("## Two");
    syntax_color(&mut process, 2, 2, vt100::Color::Rgb(0x88, 0x44, 0x11));
    syntax_color(&mut process, 3, 3, vt100::Color::Rgb(0x22, 0x55, 0x88));
    syntax_color(&mut process, 5, 0, vt100::Color::Rgb(0x11, 0x66, 0x33));
    syntax_color(&mut process, 6, 0, vt100::Color::Rgb(0x22, 0x55, 0x88));
    syntax_color(&mut process, 8, 0, vt100::Color::Rgb(0x11, 0x66, 0x33));
    std::fs::write(&file, base.replace("#225588", "#334499")).unwrap();
    run_action(&mut process, "Highlighting", 2);
    syntax_color(&mut process, 5, 0, vt100::Color::Rgb(0x66, 0x44, 0x88));
    syntax_color(&mut process, 6, 0, vt100::Color::Rgb(0x33, 0x44, 0x99));
    syntax_color(&mut process, 8, 0, vt100::Color::Rgb(0x66, 0x44, 0x88));
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// H09: real fresh config, palette repaint, user query, failed reload, and reset.
#[test]
fn highlighting_configuration_reload_keeps_last_good_revision() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("ede");
    let rules = config.join("queries/rust/highlights.scm");
    std::fs::create_dir_all(rules.parent().unwrap()).unwrap();
    let file = config.join("highlighting.toml");
    let source = directory.path().join("source.demo");
    std::fs::write(&source, "fn example() { let a: u32 = 42; }\n").unwrap();
    let theme = |hex: &str| {
        format!(
            r##"
        default_theme = "Ocean"
        [themes.Ocean]
        base = "dark"
        [themes.Ocean.colors]
        keyword = "{hex}"
        number = "#04AB27"
        [files.extensions]
        Demo = "rust"
    "##
        )
    };
    std::fs::write(&file, theme("#AA1234")).unwrap();
    std::fs::write(&rules, "(primitive_type) @number").unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [&source],
        None,
        Some(directory.path()),
        None,
    );
    process.expect("fn example()");
    syntax_color(&mut process, 2, 0, vt100::Color::Rgb(0xaa, 0x12, 0x34));
    syntax_color(&mut process, 2, 22, vt100::Color::Rgb(4, 0xab, 0x27));
    std::fs::write(&file, theme("#556677")).unwrap();
    run_action(&mut process, "Highlighting", 2);
    syntax_color(&mut process, 2, 0, vt100::Color::Rgb(0x55, 0x66, 0x77));
    syntax_color(&mut process, 2, 22, vt100::Color::Rgb(4, 0xab, 0x27));

    std::fs::write(&rules, "(missing_node_kind) @keyword").unwrap();
    std::fs::write(&file, theme("#111111")).unwrap();
    run_action(&mut process, "Highlighting", 2);
    process.expect("Syntax config error");
    syntax_color(&mut process, 2, 0, vt100::Color::Rgb(0x55, 0x66, 0x77));
    run_action(&mut process, "Tabs", 2);
    process.expect("queries/rust/highlights.scm");
    process.send(b"\x1b");
    process.expect_absent("queries/rust/highlights.scm");
    std::fs::remove_file(&rules).unwrap();
    std::fs::remove_file(&file).unwrap();
    run_action(&mut process, "Highlighting", 2);
    process.expect_absent("Syntax config error");
    syntax_color(&mut process, 2, 0, vt100::Color::Default);
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// H04/H06: an invisible overlong line disables a complete revision, and
/// foreground text and replacement still work before refresh returns syntax.
#[test]
fn highlighting_line_fallback_preserves_editor_and_recovers_on_refresh() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("source.rs");
    let mut text = String::from("fn sample() {}\r\n");
    text.push_str(&"\r\n".repeat(100));
    text.push_str("//");
    text.push_str(&"x".repeat(64 * 1024 - 1));
    text.push_str("\r\n");
    std::fs::write(&file, text.as_bytes()).unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&file));
    process.expect("Plain syntax");
    process.expect("fn sample() {}");
    syntax_color(&mut process, 2, 0, vt100::Color::Default);
    run_action(&mut process, "Tabs", 2);
    process.expect("a line exceeds 64 KiB");
    process.send(b"\x1b");
    process.expect_absent("a line exceeds 64 KiB");
    process.send(b"\x06sample\r");
    process.expect("1 match");
    process.send(b"\x1b");
    std::fs::write(&file, b"fn updated() {}\r\n").unwrap();
    process.expect("fn updated() {}");
    process.expect_absent("Plain syntax");
    syntax_color(&mut process, 2, 0, vt100::Color::Idx(14));
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
    assert_eq!(std::fs::read(&file).unwrap(), b"fn updated() {}\r\n");
}
/// H05: parking highlighted tabs releases their projection charges.
#[test]
fn a_large_session_of_highlighted_tabs_keeps_foreground_budget() {
    large_session_keeps_budget(0, 0);
}

/// Tab grouping stages 04 and 08: the same with eight pinned tabs and ten
/// groups of ten tabs in the strip.
#[test]
fn a_large_session_with_pins_and_groups_keeps_foreground_budget() {
    large_session_keeps_budget(8, 10);
}

/// Write `count` small Markdown files named after their index, each with a
/// heading that shows it.
fn headed_files(directory: &std::path::Path, count: usize) -> Vec<std::path::PathBuf> {
    (0..count)
        .map(|index| {
            let path = directory.join(format!("s{index:03}.md"));
            std::fs::write(&path, format!("# Heading {index:03}\n")).unwrap();
            path
        })
        .collect()
}

/// A configuration directory that binds the commands [`place_tabs`] uses, and
/// `more` in the same table.
fn placement_config(more: &str) -> tempfile::TempDir {
    let config = tempfile::tempdir().unwrap();
    std::fs::create_dir(config.path().join("ede")).unwrap();
    std::fs::write(
        config.path().join("ede/config.toml"),
        format!(
            "[keybindings.global]\nadd_tab_to_group = [\"F9\"]\ntoggle_pin_tab = [\"F10\"]\n{more}"
        ),
    )
    .unwrap();
    config
}

/// In a session of [`headed_files`] whose first tab is shown, pin the first
/// `pins` tabs and put the next ones in `groups` groups of ten. The tabs keep
/// their order, and the first tab after the groups is shown.
fn place_tabs(process: &mut PtyChild, pins: usize, groups: usize) {
    for index in 0..pins + groups * 10 {
        process.expect_body(&format!("# Heading {index:03}"), support::timeout());
        process.expect_status("Ready");
        if index < pins {
            process.send(b"\x1b[21~");
            process.expect_status(&format!("Pinned s{index:03}.md"));
        } else {
            process.send(b"\x1b[20~");
            process.expect(&format!("Add s{index:03}.md to a group"));
            let (group, member) = ((index - pins) / 10, (index - pins) % 10);
            // Down to the last group listed, or past it to a new one.
            process.send("\x1b[B".repeat(group).as_bytes());
            if member == 0 {
                process.send(format!("Group {group}\r").as_bytes());
                process.expect_status(&format!("Created Group {group} with s{index:03}.md"));
            } else {
                process.send(b"\r");
                process.expect_status(&format!("Added s{index:03}.md to Group {group}"));
            }
        }
        process.send(b"\x1b[19~");
    }
}

/// Wait until the heading of Markdown tab `index` is colored. Returns whether it
/// took a second try.
///
/// The analysis of a tab has 250 ms of real time, and a tab that missed them
/// stays plain. A busy machine can stand still for that long, so such a tab
/// gets one more try, as a user would give it. Nothing else does.
#[track_caller]
fn expect_highlighted_heading(process: &mut PtyChild, index: usize) -> bool {
    let mut first_try = true;
    let mut deadline = Instant::now() + support::timeout() / 10;
    loop {
        process.drain();
        let screen = process.parser.screen();
        let heading = screen.cell(2, 2 + DOCUMENT_GUTTER).unwrap();
        if heading.fgcolor() == vt100::Color::Idx(13) {
            return !first_try;
        }
        if Instant::now() >= deadline {
            let screen = screen.contents();
            run_action(process, "Tabs", 2);
            process.expect("Highlighting:");
            let details = process.parser.screen().contents();
            assert!(
                first_try,
                "tab {index} stopped highlighting: {screen}\n{details}"
            );
            process.send(b"\x1b");
            process.expect_absent("Tab Details");
            if details.contains("analysis exceeded 250 ms") {
                run_action(process, "Highlighting", 3);
            }
            first_try = false;
            deadline = support::deadline();
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// Open a large session of Markdown files, pin the first `pins` tabs, put ten
/// tabs in each of `groups` groups, and walk over every tab: each must show
/// and highlight in time. A few may take a second try.
fn large_session_keeps_budget(pins: usize, groups: usize) {
    let _turn = large_session_turn();
    let directory = tempfile::tempdir().unwrap();
    let config = placement_config("");
    let paths = headed_files(directory.path(), MANY_TABS);
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        &paths,
        None,
        Some(config.path()),
        Some(DescriptorLimit::Soft(256)),
    );
    place_tabs(&mut process, pins, groups);
    let placed = pins + groups * 10;
    if placed > 0 {
        for index in placed..MANY_TABS {
            process.expect_body(&format!("# Heading {index:03}"), support::timeout());
            process.send(b"\x1b[19~");
        }
    }
    let mut late = 0;
    for index in 0..MANY_TABS {
        process.expect_body(&format!("# Heading {index:03}"), support::timeout());
        late += usize::from(expect_highlighted_heading(&mut process, index));
        assert!(
            late <= MANY_TABS / 10,
            "{late} of {} tabs were highlighted too late",
            index + 1
        );
        if index < MANY_TABS - 1 {
            process.send(b"\x1b[19~");
        }
    }
    process.send(b"fresh \x13");
    process.expect("fresh # Heading 149");
    process.expect_status("Saved");
    assert_eq!(
        std::fs::read_to_string(&paths[149]).unwrap(),
        "fresh # Heading 149\n"
    );
    process.send(b"\x11");
    let status = process.wait();
    assert!(
        status.success(),
        "{status}: {}",
        String::from_utf8_lossy(&process.output)
    );
    process.assert_restored();
}

/// Latencies of one kind of action in a benchmark, in milliseconds.
#[derive(Default)]
struct Latency(Vec<f64>);

impl Latency {
    /// Check how soon a second window showed a change. It looks at the catalog
    /// every 250 ms, and the change with its display has to fit into one such
    /// interval: the fastest sample hardly waited for the next look, and the
    /// others wait for one interval at most.
    #[track_caller]
    fn check_followed(&self) {
        let fastest = self.0.iter().copied().fold(f64::INFINITY, f64::min);
        assert!(fastest < 250.0, "{:?}", self.0);
        let late = self.0.iter().filter(|&&time| time >= 500.0).count();
        assert!(late * 2 < self.0.len(), "{:?}", self.0);
    }

    /// Report the samples as one line and return their median.
    fn report(mut self, action: &str) -> f64 {
        self.0.sort_by(f64::total_cmp);
        let count = self.0.len();
        let median = self.0[count / 2];
        eprintln!(
            "session action={action:?} samples={count} min_ms={:.1} p50_ms={median:.1} p95_ms={:.1} max_ms={:.1}",
            self.0[0],
            self.0[count * 95 / 100],
            self.0[count - 1],
        );
        median
    }
}

/// Send `keys` and return how long each process took to show what `shown`
/// asks of its screen.
#[track_caller]
fn time_until<const N: usize>(
    mut processes: [&mut PtyChild; N],
    keys: &[u8],
    shown: [&dyn Fn(&vt100::Screen) -> bool; N],
) -> [f64; N] {
    for process in &mut processes {
        process.reset_output();
    }
    let start = Instant::now();
    processes[0].send(keys);
    let mut times = [None; N];
    let deadline = support::deadline();
    while times.iter().any(Option::is_none) {
        for ((process, shown), time) in processes.iter_mut().zip(shown).zip(&mut times) {
            process.drain();
            if time.is_none() && shown(process.parser.screen()) {
                *time = Some(start.elapsed().as_secs_f64() * 1000.0);
            }
            assert!(
                time.is_some() || Instant::now() < deadline,
                "no answer to {:?}: {}",
                String::from_utf8_lossy(keys),
                process.parser.screen().contents()
            );
        }
        thread::sleep(Duration::from_millis(1));
    }
    times.map(Option::unwrap)
}

/// Whether the screen shows `text`.
fn contains(text: &str) -> impl Fn(&vt100::Screen) -> bool + use<> {
    let text = text.to_owned();
    move |screen| screen.contents().contains(&text)
}

/// The header row, with the tab strip.
fn strip_row(screen: &vt100::Screen) -> String {
    screen.rows(0, ALL_COLUMNS).next().unwrap().to_string()
}

/// The mouse report of a click on a visible button, which has its brackets
/// or, focused, `>` and `<`.
#[track_caller]
fn click_on(process: &mut PtyChild, button: &str) -> String {
    let focused = button.replace('[', ">").replace(']', "<");
    let (row, column) = match process.find_label(&focused) {
        Some(place) => place,
        None => process.label_position(button),
    };
    format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m")
}

/// The part of [`full_session_benchmark`] that needs pins and groups: Multi
/// Select in the Tabs pane, and changes of one tab and of every tab in
/// `editor`, timed there and in `peer`, whose active tab is pinned. Returns
/// the medians of what `editor` itself showed.
fn placement_benchmark(
    editor: &mut PtyChild,
    peer: &mut PtyChild,
    tabs: usize,
    groups: usize,
) -> Vec<f64> {
    /// Time a change until `status` confirms it, and until the peer shows it.
    fn change(
        editor: &mut PtyChild,
        peer: &mut PtyChild,
        keys: &[u8],
        status: &str,
        [own, other]: [&mut Latency; 2],
    ) {
        peer.drain();
        let before = strip_row(peer.parser.screen());
        let confirmed = contains(status);
        let shown = |screen: &vt100::Screen| strip_row(screen) != before;
        let times = time_until([editor, peer], keys, [&confirmed, &shown]);
        own.0.push(times[0]);
        other.0.push(times[1]);
        // Off the beat of the peer's poll.
        thread::sleep(Duration::from_millis(300 + 7 * own.0.len() as u64));
    }

    let mut medians = Vec::new();
    peer.drain();
    let active = strip_row(peer.parser.screen());
    assert!(active.contains("▪s000"), "{active}");
    let [mut own, mut other] = <[Latency; 2]>::default();
    for _ in 0..20 {
        for done in ["Pinned s", "Unpinned s"] {
            change(editor, peer, b"\x1b[21~", done, [&mut own, &mut other]);
        }
    }
    medians.push(own.report("pin or unpin the active tab"));
    other.check_followed();
    other.report("… until the second window shows it");

    let every = match tabs {
        1_000.. => format!("{},{:03} tabs", tabs / 1_000, tabs % 1_000),
        _ => format!("{tabs} tabs"),
    };
    let (pinned, unpinned) = (format!("Pinned {every}"), format!("Unpinned {every}"));
    let every = format!(" Selected: {every} ");
    let click = click_on(editor, "[Tabs]");
    editor.send(click.as_bytes());
    editor.expect("[Multi Select: Off]");
    let [mut toggle, mut select] = <[Latency; 2]>::default();
    for _ in 0..20 {
        let click = click_on(editor, "[Multi Select: Off]");
        let on = contains("Multi Select: On");
        toggle
            .0
            .extend(time_until([editor], click.as_bytes(), [&on]));
        let click = click_on(editor, "[Select All]");
        let all = contains(&every);
        select
            .0
            .extend(time_until([editor], click.as_bytes(), [&all]));
        let click = click_on(editor, "[Clear Selection]");
        let none = |screen: &vt100::Screen| !all(screen);
        select
            .0
            .extend(time_until([editor], click.as_bytes(), [&none]));
        let click = click_on(editor, "[Multi Select: On]");
        let off = contains("Multi Select: Off");
        toggle
            .0
            .extend(time_until([editor], click.as_bytes(), [&off]));
    }
    medians.push(toggle.report("turn Multi Select on or off"));
    medians.push(select.report("select or clear every tab"));

    // Only ungrouped tabs can be pinned together: take the sections apart.
    editor.send(b"\x1b[H");
    editor.expect("Selected: Pinned");
    let click = click_on(editor, "[Unpin All]");
    editor.send(click.as_bytes());
    editor.expect_absent("▪ Pinned");
    let mut ungroup = Latency::default();
    for group in 0..groups {
        editor.send(b"\x1b[H");
        editor.expect(&format!("Selected: group Group {group}"));
        let click = click_on(editor, "[Ungroup All]");
        let done = contains(&format!("Ungrouped Group {group}"));
        ungroup
            .0
            .extend(time_until([editor], click.as_bytes(), [&done]));
        // The message can be a frame ahead of the list. Home would still find
        // the old heading then, and the highlight would follow its first tab.
        editor.expect_absent(&format!("Selected: group Group {group}"));
    }
    medians.push(ungroup.report("ungroup a group of ten"));
    let click = click_on(editor, "[Multi Select: Off]");
    editor.send(click.as_bytes());
    let [mut own, mut other] = <[Latency; 2]>::default();
    let click = click_on(editor, "[Select All]");
    editor.send(click.as_bytes());
    editor.expect(&every);
    for index in 0..10 {
        let (button, done) = [("[Pin]", &pinned), ("[Unpin]", &unpinned)][index % 2];
        let click = click_on(editor, button);
        change(editor, peer, click.as_bytes(), done, [&mut own, &mut other]);
    }
    medians.push(own.report("pin or unpin every tab"));
    other.check_followed();
    other.report("… until the second window shows it");
    editor.send(b"\x1b");
    editor.expect_absent("┌ Tabs");
    medians
}

/// Tab grouping stage 08: how fast a session of 150 tabs with eight pinned tabs and
/// ten groups answers, and how soon a second window shows a change to it.
/// `EDE_BENCH_TABS` asks for so many tabs instead.
///
/// `EDE_BENCH_PLAIN_TABS` asks for a session of so many tabs instead, none of
/// them pinned or in a group. Then only the actions are timed that builds
/// before pins and groups have too, so that `EDE_BENCH_EDITOR` can name one.
#[test]
#[ignore = "latency benchmark of a large session with pins and groups; run in release mode"]
fn full_session_benchmark() {
    const SAMPLES: usize = 40;
    let count = |name| std::env::var(name).ok().map(|count| count.parse().unwrap());
    let (tabs, pins, groups) = match count("EDE_BENCH_PLAIN_TABS") {
        Some(tabs) => (tabs, 0, 0),
        None => (count("EDE_BENCH_TABS").unwrap_or(MANY_TABS), 8, 10),
    };
    let placed = pins + groups * 10;
    assert!(placed + SAMPLES < tabs, "too few tabs");
    let _turn = large_session_turn();
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let config = (placed > 0).then(|| placement_config(""));
    let binary = std::env::var_os("EDE_BENCH_EDITOR");
    let binary = binary.unwrap_or_else(|| env!("CARGO_BIN_EXE_ede").into());
    let launch = |paths: &[std::path::PathBuf]| {
        PtyChild::other_editor(
            &binary,
            Some("xterm-256color"),
            paths,
            Some(&state),
            config.as_ref().map(tempfile::TempDir::path),
            Some(DescriptorLimit::Soft(256)),
        )
    };
    let started = Instant::now();
    let mut editor = launch(&headed_files(root.path(), tabs));
    editor.expect_body("# Heading 000", support::timeout());
    let first_text = started.elapsed();
    place_tabs(&mut editor, pins, groups);
    // Show every remaining tab once, so that all are loaded.
    for index in placed..tabs {
        editor.expect_body(&format!("# Heading {index:03}"), support::timeout());
        editor.send(b"\x1b[19~");
    }
    editor.expect_body("# Heading 000", support::timeout());
    let mut peer = launch(&[]);
    peer.expect_status("No open tabs");
    let switched = Instant::now();
    peer.choose_session("Session 1");
    peer.expect_body("# Heading 000", support::timeout());
    let attached = switched.elapsed();
    eprintln!(
        "session tabs={tabs} pins={pins} groups={groups} first_text_ms={:.0} second_window_attach_ms={:.0}",
        first_text.as_secs_f64() * 1000.0,
        attached.as_secs_f64() * 1000.0
    );
    for process in [&mut editor, &mut peer] {
        process.resize_observed(160, 45);
    }

    let mut medians = Vec::new();
    // From the first tab, which the peer keeps, to the first ungrouped one.
    editor.send("\x1b[19~".repeat(placed).as_bytes());
    editor.expect_body(&format!("# Heading {placed:03}"), support::timeout());
    let mut switch = Latency::default();
    for index in placed + 1..=placed + SAMPLES {
        let shown = contains(&format!("# Heading {index:03}"));
        let [time] = time_until([&mut editor], b"\x1b[19~", [&shown]);
        switch.0.push(time);
    }
    medians.push(switch.report("switch to the next tab"));

    editor.expect_status("Ready");
    let mut typing = Latency::default();
    for count in 1..=SAMPLES {
        let shown = contains(&format!("{}# Heading", "Z".repeat(count)));
        let [time] = time_until([&mut editor], b"Z", [&shown]);
        typing.0.push(time);
    }
    medians.push(typing.report("type a character"));
    // So that quitting asks nothing.
    editor.send(b"\x13");
    editor.expect_status("Saved");

    let mut scroll = Latency::default();
    for _ in 0..SAMPLES {
        editor.drain();
        let before = strip_row(editor.parser.screen());
        let arrow = if scroll.0.len() < SAMPLES / 2 {
            "‹"
        } else {
            "›"
        };
        let click = click_on(&mut editor, arrow);
        let shown = |screen: &vt100::Screen| strip_row(screen) != before;
        let [time] = time_until([&mut editor], click.as_bytes(), [&shown]);
        scroll.0.push(time);
    }
    medians.push(scroll.report("scroll the tab strip"));

    let mut open = Latency::default();
    let shown = |screen: &vt100::Screen| {
        let screen = screen.contents();
        screen.contains("┌ Tabs") && screen.contains("[Back]")
    };
    for _ in 0..SAMPLES {
        let click = click_on(&mut editor, "[Tabs]");
        let [time] = time_until([&mut editor], click.as_bytes(), [&shown]);
        open.0.push(time);
        editor.send(b"\x1b");
        editor.expect_absent("┌ Tabs");
    }
    medians.push(open.report("open the Tabs pane"));

    if placed > 0 {
        medians.extend(placement_benchmark(&mut editor, &mut peer, tabs, groups));
    }
    for process in [&mut editor, &mut peer] {
        process.send(b"\x11");
        assert!(process.wait().success());
        process.report_peak_rss();
        process.assert_restored();
    }
    // Far below what reads as a stall, and far above what a busy runner adds.
    assert!(medians.iter().all(|&median| median < 250.0), "{medians:?}");
}

/// How many descriptors the editor in `process` has open.
#[cfg(target_os = "linux")]
fn open_descriptors(process: &PtyChild) -> usize {
    let folder = format!("/proc/{}/fd", process.editor_pid());
    std::fs::read_dir(folder).unwrap().count()
}

/// Wait until the editor in `process` has fewer than `limit` descriptors open.
#[cfg(target_os = "linux")]
fn expect_descriptors_below(process: &mut PtyChild, limit: usize) {
    let deadline = support::deadline();
    while open_descriptors(process) >= limit {
        process.drain();
        let open = open_descriptors(process);
        assert!(Instant::now() < deadline, "{open} descriptors are open");
        thread::sleep(Duration::from_millis(5));
    }
}

/// Change how many descriptors the running editor in `process` may have open.
#[cfg(target_os = "linux")]
fn limit_descriptors(process: &PtyChild, soft: u64) {
    use nix::libc;
    let pid = process.editor_pid().as_raw();
    let mut limits = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: both pointers are to a valid `rlimit` or null, as prlimit allows.
    unsafe {
        let nofile = libc::RLIMIT_NOFILE;
        assert_eq!(libc::prlimit(pid, nofile, std::ptr::null(), &mut limits), 0);
        limits.rlim_cur = soft;
        assert_eq!(libc::prlimit(pid, nofile, &limits, std::ptr::null_mut()), 0);
    }
}

/// Hold the returned guard for a test that opens about a hundred tabs or more.
/// Such tests run one at a time, so that together they do not take every core
/// from the timing of the tests beside them.
fn large_session_turn() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Write `count` small files named after `prefix` and their index, each
/// holding its own name.
fn numbered_files(
    directory: &std::path::Path,
    prefix: &str,
    count: usize,
) -> Vec<std::path::PathBuf> {
    (0..count)
        .map(|index| {
            let name = format!("{prefix}-{index:03}");
            let path = directory.join(format!("{name}.txt"));
            std::fs::write(&path, format!("body {name}\n")).unwrap();
            path
        })
        .collect()
}

/// C5: a session of 150 tabs comes back after Quit in the same order, with
/// its carets and scratches.
#[test]
fn a_large_session_survives_quit_and_relaunch() {
    let _turn = large_session_turn();
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("state");
    let paths = numbered_files(directory.path(), "f", MANY_TABS - 2);
    let mut first = PtyChild::editor_with_state(Some("xterm-256color"), &paths, Some(&profile));
    first.expect_body("body f-000", support::timeout());
    first.expect_status("Ready");
    // Only the tab on screen was loaded.
    assert_eq!(document_folders(&profile).len(), 1);
    #[cfg(target_os = "linux")]
    expect_descriptors_below(&mut first, 40);
    first.send(b"\x1b[C\x1b[C\x1b[C");
    first.expect("Ln 1, Col 4");
    for (label, text) in [("Untitled 1", "scratch one"), ("Untitled 2", "scratch two")] {
        first.send(b"\x0e");
        first.expect_active_tab(label);
        first.expect_status("Ready");
        first.send(text.as_bytes());
        first.expect_body(text, support::timeout());
    }
    first.send(b"\x11");
    assert!(first.wait().success());
    first.assert_restored();

    let mut second = PtyChild::editor_with_state(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        Some(&profile),
    );
    second.expect_status("No open tabs");
    second.choose_session("Session 1");
    second.expect_body("scratch two", support::timeout());
    second.expect("Ln 1, Col 12");
    second.send(b"\x1b[18~");
    second.expect_body("scratch one", support::timeout());
    second.send(b"\x1b[19~");
    second.expect_body("scratch two", support::timeout());
    for index in 0..paths.len() {
        second.send(b"\x1b[19~");
        second.expect_body(&format!("body f-{index:03}"), support::timeout());
        if index == 0 {
            second.expect("Ln 1, Col 4");
        }
    }
    // The tabs used last keep their files open, and the others sleep.
    assert_eq!(document_folders(&profile).len(), MANY_TABS);
    #[cfg(target_os = "linux")]
    expect_descriptors_below(&mut second, 80);
    let awake = |folder: &std::path::PathBuf| !folder.join("view").exists();
    wait_until(&mut second, "more than 12 tabs stay awake", || {
        let folders = document_folders(&profile).into_iter();
        folders.filter(awake).count() <= 12
    });
    second.send(b"\x1b[19~");
    second.expect_body("scratch one", support::timeout());
    second.send(b"\x11");
    assert!(second.wait().success());
    second.assert_restored();
}

/// C9: a large file opens, edits and saves as the last tab of a full
/// session under the default storage limits.
#[test]
fn a_large_file_edits_beside_many_tabs() {
    let _turn = large_session_turn();
    let directory = tempfile::tempdir().unwrap();
    let mut paths = numbered_files(directory.path(), "f", MANY_TABS - 1);
    let large = directory.path().join("large.txt");
    let line = "a line of ordinary text in a large file\n";
    let body = format!("large start\n{}", line.repeat((32 << 20) / line.len()));
    std::fs::write(&large, &body).unwrap();
    paths.push(large.clone());
    let mut process = PtyChild::editor_with_args(Some("xterm-256color"), &paths);
    process.expect_body("body f-000", support::timeout());
    process.send(b"\x1b[18~");
    process.expect_body("large start", support::timeout());
    process.expect_status("Ready");
    process.send(b"edited \x13");
    process.expect_body("edited large start", support::timeout());
    process.expect_status("Saved");
    let saved = std::fs::read_to_string(&large).unwrap();
    assert!(saved == format!("edited {body}"), "{} bytes", saved.len());
    process.send(b"\x1b[19~");
    process.expect_body("body f-000", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Under a hard limit of 256 descriptors a hundred tabs all open, edit and
/// save, because those that are not in use have no file open.
#[test]
fn a_low_descriptor_limit_does_not_limit_the_tabs() {
    let _turn = large_session_turn();
    let directory = tempfile::tempdir().unwrap();
    let paths = numbered_files(directory.path(), "f", 100);
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        &paths,
        None,
        None,
        Some(DescriptorLimit::Hard(256)),
    );
    process.expect_body("body f-000", support::timeout());
    process.expect_status("Ready");
    for index in 1..paths.len() {
        process.send(b"\x1b[19~");
        process.expect_body(&format!("body f-{index:03}"), support::timeout());
    }
    process.send(b"\x1b[19~");
    process.expect_body("body f-000", support::timeout());
    process.send(b"kept \x13");
    process.expect_body("kept body f-000", support::timeout());
    process.expect_status("Saved");
    assert_eq!(
        std::fs::read_to_string(&paths[0]).unwrap(),
        "kept body f-000\n"
    );
    process.expect_absent("Too many open files");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// C10: when descriptors run out, the tab that is shown says so and keeps its
/// text, and it is shown by itself once there are some again. The other tabs
/// are not harmed.
#[cfg(target_os = "linux")]
#[test]
fn running_out_of_descriptors_fails_only_the_tab_being_shown() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("state");
    let paths = numbered_files(directory.path(), "f", 20);
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), &paths, Some(&profile));
    process.expect_body("body f-000", support::timeout());
    process.expect_status("Ready");
    process.send(b"mine ");
    process.expect_body("mine body f-000", support::timeout());
    for index in 1..paths.len() - 1 {
        process.send(b"\x1b[19~");
        process.expect_body(&format!("body f-{index:03}"), support::timeout());
    }
    let asleep = |folder: &std::path::PathBuf| folder.join("view").exists();
    wait_until(&mut process, "no tab went to sleep", || {
        document_folders(&profile).iter().any(asleep)
    });

    // One that was never loaded, and New.
    limit_descriptors(&process, 32);
    process.send(b"\x1b[19~");
    process.expect("Too many open files");
    process.send(b"\x1b");
    process.expect_absent("┌ Details");
    process.send(b"\x0e");
    process.expect("Too many open files");
    process.send(b"\x1b");
    process.expect_absent("┌ Details");
    // One that sleeps, with edits that were not saved.
    process.send(b"\x1b[19~");
    process.expect("┌ Details");
    process.send(b"\x1b");
    process.expect_absent("┌ Details");
    process.expect_active_tab("* f-000.txt");
    process.expect_status("Too many open files");
    limit_descriptors(&process, 1024);
    process.expect_body("mine body f-000", support::timeout());
    process.send(b"all \x13");
    process.expect_body("mine all body f-000", support::timeout());
    process.expect_status("Saved");
    assert_eq!(
        std::fs::read_to_string(&paths[0]).unwrap(),
        "mine all body f-000\n"
    );
    process.send(b"\x1b[19~");
    process.expect_body("body f-001", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// C11: one window attaches three large sessions in turn and returns to the
/// first. Tabs in each open and edit, and only those that were used have files
/// open.
#[test]
fn a_window_visits_three_large_sessions() {
    let _turn = large_session_turn();
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("state");
    let names = ["one", "two", "three"];
    for name in names {
        let paths = numbered_files(directory.path(), name, MANY_TABS);
        let mut editor =
            PtyChild::editor_with_state(Some("xterm-256color"), &paths, Some(&profile));
        editor.expect_body(&format!("body {name}-000"), support::timeout());
        editor.send(b"\x11");
        assert!(editor.wait().success());
    }
    let mut window = PtyChild::editor_with_options(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        Some(&profile),
        None,
        Some(DescriptorLimit::Soft(256)),
    );
    window.expect_status("No open tabs");
    for (index, name) in names.iter().enumerate() {
        window.choose_session(&format!("Session {}", index + 1));
        window.expect_body(&format!("body {name}-000"), support::timeout());
        window.send(b"\x1b[18~");
        window.expect_body(&format!("body {name}-149"), support::timeout());
        // The text can be a read-only preview, which takes no input yet.
        window.expect_status("Ready");
        window.send(b"new \x13");
        window.expect_body(&format!("new body {name}-149"), support::timeout());
        window.expect_status("Saved");
        // The heading drops its saving mark next, and moving the strip then
        // would cancel a click on the session button.
        window.expect_absent("↑ ");
    }
    #[cfg(target_os = "linux")]
    expect_descriptors_below(&mut window, 80);
    window.choose_session("Session 1");
    window.expect_body("new body one-149", support::timeout());
    window.send(b"\x11");
    assert!(window.wait().success());
    window.assert_restored();
}

/// H08: exercise both the size fallback and real parser work while search scans a parked 1 GiB tab.
#[test]
#[ignore = "allocates a large file and samples two live processes"]
fn large_highlighting_and_search_overlap() {
    let directory = tempfile::tempdir().unwrap();
    let syntax = directory.path().join("syntax.rs");
    let large = directory.path().join("oversize.rs");
    let mut writer = File::create(&syntax).unwrap();
    writer.write_all(b"fn LEADING_TOKEN() {}\n").unwrap();
    let comment = format!("// {}\n", "x".repeat(40 * 1024 - 4));
    for _ in 0..510 {
        writer.write_all(comment.as_bytes()).unwrap();
    }
    writer.sync_all().unwrap();
    drop(writer);
    let mut writer = File::create(&large).unwrap();
    let block = b"ordinary-search-data\n".repeat(1 << 15);
    let mut size = 0u64;
    let mut synced = 0u64;
    while size < 1 << 30 {
        let bytes = (block.len() as u64).min((1 << 30) - size) as usize;
        writer.write_all(&block[..bytes]).unwrap();
        size += bytes as u64;
        if size - synced >= 8 << 20 {
            writer.sync_data().unwrap();
            #[cfg(target_os = "linux")]
            nix::fcntl::posix_fadvise(
                &writer,
                synced as i64,
                (size - synced) as i64,
                nix::fcntl::PosixFadviseAdvice::POSIX_FADV_DONTNEED,
            )
            .unwrap();
            synced = size;
        }
    }
    writer.sync_all().unwrap();
    drop(writer);
    eprintln!(
        "highlight_search fixtures_ready active_bytes={} inactive_bytes={size}",
        std::fs::metadata(&syntax).unwrap().len()
    );

    let started = Instant::now();
    let mut process = PtyChild::editor_with_args(Some("xterm-256color"), [&syntax, &large]);
    process.expect_body("fn LEADING_TOKEN()", Duration::from_secs(10));
    let first = started.elapsed();
    process.send(b"\x1b[19~");
    process.expect_body("ordinary-search-data", Duration::from_secs(120));
    process.expect_with_timeout("Plain syntax", Duration::from_secs(120));
    process.send(b"\x1b[18~");
    process.expect_body("fn LEADING_TOKEN()", Duration::from_secs(10));
    process.send(b"\x06ABSENT_MARKER");
    process.click_label("Options", 1);
    // `[Current tab]` comes up where Options was. The parser has to be at work
    // during the scan, so click its other end instead of waiting until the
    // click cannot be the second of a double-click.
    process.click_label("tab]", 1);
    process.click_label("[Find]", 1);
    process.expect("Searching");

    let pid = process.editor_pid().as_raw();
    let mut peak_editor = 0;
    let mut peak_worker = 0;
    let mut worker_sample = None;
    let mut overlap = false;
    let mut max_input = Duration::ZERO;
    let detect = Instant::now();
    while Instant::now() - detect < Duration::from_secs(10) {
        process.drain();
        let screen = process.parser.screen().contents();
        if !screen.contains("Searching") {
            break;
        }
        let output = Command::new("ps")
            .args(["-ax", "-o", "pid=,ppid=,rss=,state=,time="])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "ps: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let mut fields = line.split_whitespace();
            let (Some(child), Some(parent), Some(rss)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let rss = rss.parse::<u32>().unwrap();
            if child.parse::<i32>() == Ok(pid) {
                peak_editor = peak_editor.max(rss);
            }
            if parent.parse::<i32>() == Ok(pid) {
                peak_worker = peak_worker.max(rss);
                let state = fields.next().unwrap_or_default();
                let now = fields.next().unwrap_or_default();
                let used_cpu =
                    worker_sample
                        .as_ref()
                        .is_some_and(|(old_pid, old_time): &(String, String)| {
                            old_pid == child && old_time != now
                        });
                overlap |=
                    screen.contains("/1073741824 bytes") && (state.starts_with('R') || used_cpu);
                worker_sample = Some((child.into(), now.into()));
            }
        }
        thread::sleep(Duration::from_millis(3));
    }
    assert!(
        overlap,
        "no active parser CPU sampled during the 1 GiB scan"
    );
    process.send(b"\x1b[17~"); // F6 transfers focus to the document.
    for count in 1..=8 {
        let event = Instant::now();
        process.send(b" ");
        process.expect_body(
            &format!("{}fn LEADING_TOKEN", " ".repeat(count)),
            support::timeout(),
        );
        max_input = max_input.max(event.elapsed());
    }
    process.click_label("[×]", 1);
    process.expect_absent("[×]");
    process.send(b"\x13");
    process.expect_with_timeout("Saved", Duration::from_secs(30));
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
    eprintln!(
        "highlight_search first_text_ms={:.3} max_input_ms={:.3} editor_sample_kib={peak_editor} worker_sample_kib={peak_worker}",
        first.as_secs_f64() * 1000.0,
        max_input.as_secs_f64() * 1000.0
    );
    process.report_peak_rss();
}

/// H06: projected source style covers the entire grapheme and yields to selection and search.
#[test]
fn syntax_color_yields_to_selection_and_current_match() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("style.md");
    std::fs::write(&path, "# Note 界e\u{301}\tend\n").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect("# Note 界e\u{301}");
    syntax_color(&mut process, 2, 2, vt100::Color::Idx(13));
    syntax_color(&mut process, 2, 7, vt100::Color::Idx(13));
    process.send(b"\x01");
    syntax_color(&mut process, 2, 2, vt100::Color::Idx(15));
    syntax_color(&mut process, 2, 7, vt100::Color::Idx(15));
    assert_eq!(
        process
            .parser
            .screen()
            .cell(2, 7 + DOCUMENT_GUTTER)
            .unwrap()
            .bgcolor(),
        vt100::Color::Idx(4)
    );
    process.send(b"\x06Note\r");
    process.expect("1 match");
    syntax_color(&mut process, 2, 2, vt100::Color::Idx(0));
    assert_eq!(
        process
            .parser
            .screen()
            .cell(2, 2 + DOCUMENT_GUTTER)
            .unwrap()
            .bgcolor(),
        vt100::Color::Idx(5)
    );
    process.send(b"\x1b");
    process.expect_absent("Find:");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Mouse activation should keep the item under the first click at the same screen position.
#[test]
fn picker_double_click_keeps_scrolled_rows_stationary() {
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("original.txt");
    std::fs::write(&original, "original").unwrap();
    for index in 0..26 {
        let path = directory.path().join(format!("entry-{index:02}.txt"));
        std::fs::write(path, format!("unique document bytes {index}")).unwrap();
    }
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&original));
    process.expect_status("Ready");
    process.send(b"\x0f");
    process.expect("entry-00.txt");
    process.send(b"\x1b[B".repeat(20).as_slice());
    process.expect("entry-20.txt");
    process.click_label("entry-10.txt", 2);
    process.expect_body("unique document bytes 10", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// A pointer release on another row interrupts the earlier click even without a drag event.
#[test]
fn picker_mismatched_release_interrupts_double_click() {
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("original.txt");
    std::fs::write(&original, "original").unwrap();
    std::fs::write(
        directory.path().join("first.txt"),
        "unexpected first file payload",
    )
    .unwrap();
    std::fs::write(directory.path().join("second.txt"), "second file payload").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&original));
    process.expect_status("Ready");
    process.send(b"\x0f");
    process.expect("second.txt");
    let coord = |label: &str| {
        process
            .parser
            .screen()
            .rows(0, ALL_COLUMNS)
            .enumerate()
            .find_map(|(row, text)| {
                text.find(label).map(|start| {
                    (
                        unicode_width::UnicodeWidthStr::width(&text[..start]) + 1,
                        row + 1,
                    )
                })
            })
            .unwrap()
    };
    let (x1, y1) = coord("first.txt");
    let (x2, y2) = coord("second.txt");
    let click = format!("\x1b[<0;{x1};{y1}M\x1b[<0;{x1};{y1}m");
    let mismatch = format!("\x1b[<0;{x1};{y1}M\x1b[<0;{x2};{y2}m");
    process.send(format!("{click}{mismatch}{click}").as_bytes());
    let deadline = Instant::now() + Duration::from_millis(400);
    while Instant::now() < deadline {
        process.drain();
        let screen = process.parser.screen().contents();
        assert!(
            !screen.contains("unexpected first file payload"),
            "{screen}"
        );
        thread::sleep(Duration::from_millis(5));
    }
    process.expect("Open file");
    process.send(b"\x1b");
    process.expect_absent("Open file");
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// M1/M2: A compact chooser preserves the checks and moves the actual edited document.
#[test]
fn move_tabs_compact_cancel_and_undo() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("state");
    let launch = || {
        PtyChild::editor_with_state(
            Some("xterm-256color"),
            std::iter::empty::<&str>(),
            Some(&profile),
        )
    };
    let mut editor = launch();
    editor.expect_status("No open tabs");
    editor.resize(40, 8);
    editor.open_sessions();
    editor.click_label("[New]", 1);
    editor.expect("New session");
    editor.send(b"Planning\r");
    editor.expect_absent("New session");
    editor.new_scratch();
    editor.send(b"carry");
    editor.expect_body("carry", support::timeout());
    editor.click_label("[Tabs]", 1);
    editor.expect("[Multi Select: Off]");
    // Space turns Multi Select on and checks the highlighted tab.
    editor.send(b" ");
    editor.expect(" Selected: 1 tab ");
    editor.click_label("[Move]", 1);
    editor.expect("[Move Here]");
    editor.expect("default");
    editor.send(b"\x1b");
    editor.expect(" Selected: 1 tab ");
    editor.click_label("[Clear]", 1);
    editor.expect(" Nothing selected ");
    editor.click_label("[ ]", 1);
    editor.expect(" Selected: 1 tab ");
    editor.click_label("[Move]", 1);
    editor.expect("[Move Here]");
    editor.click_label("default", 2);
    editor.expect_status("No open tabs");
    editor.choose_session("default");
    editor.expect_body("carry", support::timeout());
    editor.send(b"\x1a");
    editor.expect_absent("carry");
    editor.send(b"\x11");
    assert!(editor.wait().success());
}

/// M2. A peer parks its source view before a mixed move and observes only published bytes.
#[test]
fn move_tabs_mixed_peer_save_and_relaunch() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("state");
    let file = directory.path().join("notes.txt");
    let other = directory.path().join("stay.txt");
    std::fs::write(&file, b"\xef\xbb\xbfbase\r\n").unwrap();
    std::fs::write(&other, b"stays here").unwrap();
    let launch = || {
        PtyChild::editor_with_state(
            Some("xterm-256color"),
            std::iter::empty::<&str>(),
            Some(&profile),
        )
    };
    let mut editor =
        PtyChild::editor_with_state(Some("xterm-256color"), [&file, &other], Some(&profile));
    editor.expect_body("base", support::timeout());
    editor.expect_status("Ready");
    let mut peer = launch();
    peer.expect_status("No open tabs");
    peer.choose_session("Session 1");
    peer.expect_body("base", support::timeout());
    peer.expect_status("Ready");
    peer.expect_absent("…");
    peer.expect_absent("↓");
    peer.expect_visible_cursor((2, DOCUMENT_GUTTER));
    peer.send(b"\x1b[C");
    peer.expect_status("Col 2");
    peer.expect_absent("↓");
    peer.choose_session("default");
    peer.expect_status("No open tabs");
    editor.send(b"\x1b[200~local \x1b[201~");
    editor.expect_body("local base", support::timeout());
    editor.send(b"\x0e");
    editor.expect_active_tab("Untitled 1");
    editor.expect_status("Ready");
    editor.send(b"scratch contents");
    editor.expect_body("scratch contents", support::timeout());
    editor.click_label("[Tabs]", 1);
    editor.click_label("[Multi Select: Off]", 1);
    editor.click_label("[Select All]", 1);
    editor.expect(" Selected: 3 tabs ");
    editor.send(b"\x1b[A ");
    editor.expect(" Selected: 2 tabs ");
    editor.click_label("[Move to Session]", 1);
    editor.click_label("[Move Here]", 1);
    editor.expect_body("stays here", support::timeout());
    editor.expect_absent("notes.txt");
    peer.expect("notes.txt");
    // An empty peer shows the first arriving row without a tab switch.
    peer.expect_body("base", support::timeout());
    peer.expect_status("Col 2");
    peer.expect_absent("local base");
    peer.send(b"\x1b[19~");
    peer.expect_body("scratch contents", support::timeout());
    editor.choose_session("default");
    editor.expect_body("local base", support::timeout());
    assert_eq!(std::fs::read(&file).unwrap(), b"\xef\xbb\xbfbase\r\n");
    editor.send(b"\x1a");
    editor.expect_body("base", support::timeout());
    editor.expect_absent("local base");
    editor.send(b"saved ");
    editor.expect_body("saved base", support::timeout());
    editor.send(b"\x13");
    editor.expect_status("Saved");
    assert_eq!(std::fs::read(&file).unwrap(), b"\xef\xbb\xbfsaved base\r\n");
    for window in [&mut editor, &mut peer] {
        window.send(b"\x11");
        assert!(window.wait().success());
    }
    let mut reopened = launch();
    reopened.expect("notes.txt");
    reopened.expect_status("Ready");
    reopened.expect_absent("…");
    reopened.expect_absent("↓");
    reopened.click_label("notes.txt", 1);
    reopened.expect_body("saved base", support::timeout());
    reopened.send(b"\x1b[19~");
    reopened.expect_body("scratch contents", support::timeout());
    reopened.choose_session("Session 1");
    reopened.expect_body("stays here", support::timeout());
    reopened.expect_absent("notes.txt");
    reopened.send(b"\x11");
    assert!(reopened.wait().success());
}

/// M1/M3. Off-screen checks and the original edits survive a whole-batch rejection.
#[test]
fn move_tabs_duplicate_keeps_checks_across_resize_and_dismissal() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("state");
    let file = directory.path().join("overlap.txt");
    std::fs::write(&file, b"original").unwrap();
    let launch = || PtyChild::editor_with_state(Some("xterm-256color"), [&file], Some(&profile));
    let mut first = launch();
    first.expect_body("original", support::timeout());
    let mut editor = launch();
    editor.expect_body("original", support::timeout());
    editor.expect_status("Ready");
    editor.send(&[0x0e; 4]);
    editor.expect_active_tab("Untitled 4");
    editor.send(b"keep this");
    editor.expect_body("keep this", support::timeout());
    editor.resize(40, 8);
    editor.click_label("[Tabs]", 1);
    editor.expect("[Multi Select: Off]");
    // Shift+Tab goes from the list to the filter and to Multi Select, and Tab
    // from there to Select All and Clear Selection, which exists once a tab is
    // checked. The buttons have short labels in this narrow window.
    editor.send(b"\x1b[Z\x1b[Z\r");
    editor.expect(">Multi: On<");
    editor.expect(" Nothing selected ");
    editor.send(b"\t\r");
    editor.expect(" Selected: 5 tabs ");
    editor.send(b"\t\r");
    editor.expect(" Nothing selected ");
    // Clear Selection is gone again, so Select All has the focus.
    editor.click_label(">All<", 1);
    editor.expect(" Selected: 5 tabs ");
    editor.click_label("[Move]", 1);
    editor.expect("[Move Here]");
    editor.send(b"\x1b[<0;1;1M\x1b[<0;1;1m");
    editor.expect(" Selected: 5 tabs ");
    editor.resize(80, 24);
    editor.expect("overlap.txt");
    editor.click_label("[Move to Session]", 1);
    editor.expect("[Move Here]");
    editor.click_label("[Back]", 1);
    editor.expect(" Selected: 5 tabs ");
    editor.expect_absent("Move to session");
    // From the list: Back, Pin, Add to Group, then Move to Session.
    editor.send(b"\t\t\t\t\r");
    editor.expect("Move to session");
    editor.expect("[Move Here]");
    let (row, column) = editor.label_position("Session 1");
    editor.send(b"\x1b[B");
    // Wait for the navigation to appear on screen before submitting the move.
    background_color(
        &mut editor,
        (row - 1) as u16,
        (column - 1) as u16,
        vt100::Color::Idx(6),
    );
    editor.send(b"\r");
    editor.expect("Path already open in destination");
    editor.click_label("[Back]", 1);
    editor.expect(" Selected: 5 tabs ");
    editor.send(b"\x1b");
    editor.expect_body("keep this", support::timeout());
    for window in [&mut editor, &mut first] {
        window.send(b"\x11");
        assert!(window.wait().success());
    }
}

/// U5. Close N closes the checked tabs in order. Cancel at an unsaved tab
/// keeps it and later tabs checked; Discard continues. Disk bytes are untouched.
#[test]
fn close_tabs_batch_stops_on_cancel_and_continues_on_discard() {
    let directory = tempfile::tempdir().unwrap();
    let files: Vec<_> = ["one.txt", "two.txt", "three.txt"]
        .iter()
        .map(|name| {
            let path = directory.path().join(name);
            std::fs::write(&path, name.as_bytes()).unwrap();
            path
        })
        .collect();
    let mut editor = PtyChild::editor_with_args(Some("xterm-256color"), &files);
    editor.expect_status("Ready");
    editor.send(b"\x1b[19~"); // F8: next tab.
    editor.expect_body("two.txt", support::timeout());
    // Startup loads continue after "Ready", and a loading tab shows a
    // read-only preview that ignores typing. The caret appears once it loads.
    editor.expect_visible_cursor((2, DOCUMENT_GUTTER));
    editor.send(b"edited ");
    editor.expect_body("edited two.txt", support::timeout());
    editor.click_label("[Tabs]", 1);
    editor.click_label("[Multi Select: Off]", 1);
    editor.click_label("[Select All]", 1);
    editor.expect(" Selected: 3 tabs ");
    editor.click_label("[Close 3]", 1);
    editor.expect("Close 2 of 3");
    editor.expect(">Cancel<");
    editor.send(b"\r");
    editor.expect("┌ Tabs ");
    editor.expect(" Selected: 2 tabs ");
    editor.expect_absent("one.txt");
    // Focus returns to the button that started the batch.
    editor.click_label(">Close 2<", 1);
    editor.expect("Close 1 of 2");
    editor.click_label("[Discard]", 1);
    editor.expect_status("No open tabs");
    for (path, name) in files.iter().zip(["one.txt", "two.txt", "three.txt"]) {
        assert_eq!(std::fs::read_to_string(path).unwrap(), name);
    }
    editor.send(b"\x11");
    assert!(editor.wait().success());
}

/// Closing an inactive tab from Tabs redraws the active document without
/// further input. Found in the Stage 6 live run, where the editor stayed blank
/// with `Ln …, Col …` until the next key.
#[test]
fn close_tabs_of_inactive_tab_keeps_active_document_drawn() {
    let directory = tempfile::tempdir().unwrap();
    let files: Vec<_> = ["one.txt", "two.txt", "three.txt"]
        .iter()
        .map(|name| {
            let path = directory.path().join(name);
            std::fs::write(&path, format!("{name} body")).unwrap();
            path
        })
        .collect();
    let mut editor = PtyChild::editor_with_args(Some("xterm-256color"), &files);
    editor.expect_body("one.txt body", support::timeout());
    editor.expect_status("Ready");
    // The other startup loads can still change the header after "Ready".
    editor.expect_absent("↓");
    editor.expect_absent("…");
    editor.click_label("[Tabs]", 1);
    editor.expect("┌ Tabs ");
    // The highlight starts on the active tab; move it to three.txt and check it.
    editor.expect(" Selected: one.txt ");
    editor.send(b"\x1b[B\x1b[B ");
    editor.expect(" Selected: 1 tab ");
    editor.click_label("[Close 1]", 1);
    editor.expect_absent("┌ Tabs ");
    editor.expect_absent("three.txt");
    // No further input: the active document must be drawn with its caret.
    editor.expect_body("one.txt body", support::timeout());
    editor.expect_status("Ln 1, Col 1");
    editor.send(b"\x11");
    assert!(editor.wait().success());
}

/// M2. The last moved dirty file remains guarded even when the active session is empty.
#[test]
fn move_tabs_quit_guards_only_parked_file() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("parked.txt");
    std::fs::write(&file, b"original").unwrap();
    let mut editor = PtyChild::editor_with_args(Some("xterm-256color"), [&file]);
    editor.expect_body("original", support::timeout());
    editor.expect_status("Ready");
    editor.send(b"unsaved ");
    editor.expect_body("unsaved original", support::timeout());
    editor.click_label("[Tabs]", 1);
    editor.click_label("[Move to Session]", 1);
    editor.expect("[Move Here]");
    editor.send(b"\r");
    editor.expect_status("No open tabs");
    editor.send(b"\x11");
    editor.expect_quit_confirmation("parked.txt");
    editor.send(b"\r");
    // The buttons are in the last row of the prompt.
    editor.expect_absent("[Save]");
    assert_eq!(std::fs::read(&file).unwrap(), b"original");
    editor.send(b"\x11");
    editor.expect_quit_confirmation("parked.txt");
    editor.click_label("[Save]", 1);
    assert!(editor.wait().success());
    assert_eq!(std::fs::read(&file).unwrap(), b"unsaved original");
}

/// M1. An incomplete intervening gesture breaks double-click continuity.
#[test]
fn move_tabs_stale_double_click_cannot_transfer() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("state");
    let mut editor = PtyChild::editor_with_state(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        Some(&profile),
    );
    editor.expect_status("No open tabs");
    for name in ["Blue", "Red"] {
        editor.open_sessions();
        editor.click_label("[New]", 1);
        editor.expect("New session");
        editor.send(format!("{name}\r").as_bytes());
        editor.expect_absent("New session");
        // The status already read "No open tabs"; wait for the attach itself so
        // the next click is not sent while the window is still switching.
        editor.expect(name);
        editor.expect_absent("| working");
        editor.expect_status("No open tabs");
    }
    editor.new_scratch();
    editor.click_label("[Tabs]", 1);
    editor.click_label("[Move to Session]", 1);
    editor.expect("[Move Here]");
    let (y, x) = editor.label_position("default");
    let (other_y, other_x) = editor.label_position("Blue");
    let click = format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m");
    let mismatch = format!("\x1b[<0;{x};{y}M\x1b[<0;{other_x};{other_y}m");
    // Focus moves from the list to Back, then to Move Here.
    editor.send(format!("{click}{mismatch}{click}\t\t").as_bytes());
    editor.expect(">Move Here<");
    editor.send(b"\x1b");
    editor.expect(" Selected: ");
    editor.send(b"\x1b");
    editor.expect_absent(" Selected: ");
    editor.expect_status("Ready");
    editor.send(b"\x11");
    assert!(editor.wait().success());
}

/// M3. A live producer blocks the move until its contents become an editable scratch.
#[test]
fn move_tabs_requires_completed_stdin() {
    let (mut editor, mut producer) = piped_editor_with_options(&["--safe-config", "--"], None);
    producer.write_all(b"stdin body").unwrap();
    editor.expect_body("stdin body", support::timeout());
    editor.click_label("[Tabs]", 1);
    editor.click_label("[Move to Session]", 1);
    editor.click_label("[Move Here]", 1);
    editor.expect("Cannot move a live stream");
    editor.click_label("[Back]", 1);
    editor.expect(" Selected: ");
    editor.send(b"\x1b");
    editor.expect_absent(" Selected: ");
    drop(producer);
    editor.expect_status("Editable scratch");
    editor.click_label("Tabs", 1);
    editor.click_label("[Move to Session]", 1);
    editor.click_label("[Move Here]", 1);
    editor.expect_status("No open tabs");
    editor.choose_session("default");
    editor.expect_body("stdin body", support::timeout());
    editor.send(b"\x11");
    assert!(editor.wait().success());
}

/// M3. A private comparison stays in its window, even when included in a batch.
#[test]
fn move_tabs_private_comparison_rejected() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("test.txt");
    std::fs::write(&file, b"base").unwrap();
    let mut editor = PtyChild::editor_with_args(Some("xterm-256color"), [&file]);
    editor.expect_status("Ready");
    editor.send(b"private ");
    editor.expect_body("private base", support::timeout());
    std::fs::write(&file, b"published").unwrap();
    editor.send(b"\x13");
    editor.click_label("[Open Saved Version]", 1);
    editor.expect_body("published", support::timeout());
    editor.expect_status("Ready");
    editor.click_label("[Tabs]", 1);
    // On its own it is not offered a move, so check a scratch as well.
    editor.expect("      [Details] [Close]│");
    editor.expect(" Selected: ");
    editor.send(b"\x1b");
    editor.expect_absent(" Selected: ");
    editor.send(b"\x0e");
    editor.expect_active_tab("Untitled 1");
    editor.expect_status("Ready");
    editor.click_label("[Tabs]", 1);
    editor.click_label("[Multi Select: Off]", 1);
    editor.click_row("[ ]  Saved version");
    editor.click_row("[ ]  ~Untitled 1");
    editor.expect(" Selected: 2 tabs ");
    editor.click_label("[Move to Session]", 1);
    editor.click_label("[Move Here]", 1);
    editor.expect("Cannot move a private comparison");
    editor.click_label("[Back]", 1);
    editor.expect(" Selected: ");
    editor.send(b"\x1b");
    editor.expect_absent(" Selected: ");
    editor.send(b"\x1b[18~");
    editor.expect_body("published", support::timeout());
    editor.send(b"\x1b[18~");
    editor.expect_body("private base", support::timeout());
    editor.send(b"\x11");
    editor.expect_quit_confirmation("test.txt");
    editor.click_label("[Discard]", 1);
    assert!(editor.wait().success());
}

/// Q1/Q2: At 40×8, cancel a close, then Save Individually while a peer watches.
#[test]
fn close_session_compact_save_individually_moves_peer() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("state");
    let saved = directory.path().join("draft.txt");
    let launch = || {
        PtyChild::editor_with_state(
            Some("xterm-256color"),
            std::iter::empty::<&str>(),
            Some(&profile),
        )
    };
    let mut editor = launch();
    editor.expect_status("No open tabs");
    editor.resize(40, 8);
    editor.open_sessions();
    editor.click_label("[New]", 1);
    editor.expect("New session");
    editor.send(b"Work\r");
    editor.expect_absent("New session");
    editor.new_scratch();
    editor.send(b"draft");
    editor.expect_body("draft", support::timeout());
    let mut peer = launch();
    peer.expect_status("No open tabs");
    peer.choose_session("Work");
    // The unsaved scratch text stays private to the editor until checkpointed.
    peer.expect("Untitled 1");

    editor.open_sessions();
    editor.expect("[Close]");
    editor.send(b"\x1b");
    editor.expect_absent("[Close]");
    editor.open_sessions();
    editor.click_label("[Close]", 1);
    // The peer warning leads the compact dialog; the name is in its title.
    editor.expect("Close Work");
    editor.expect("1 other window will switch to");
    editor.expect("[Save Individually]");
    // Cancel is focused first; Enter backs out and the peer stays.
    editor.send(b"\r");
    editor.expect_absent("[Save Individually]");
    peer.expect("Untitled 1");

    editor.open_sessions();
    editor.click_label("[Close]", 1);
    editor.click_label("[Save Individually]", 1);
    editor.expect("1 of 1: Save");
    editor.send(saved.as_os_str().as_encoded_bytes());
    editor.send(b"\r");
    editor.expect_status("Closed Work");
    peer.expect_status("Work was closed. Switched to default.");
    peer.expect_absent("Untitled 1");
    assert_eq!(std::fs::read(&saved).unwrap(), b"draft");
    editor.open_sessions();
    editor.expect("> default");
    // Only the permanent default remains, so Close is unavailable.
    editor.expect("[Switch]");
    editor.expect_absent("[Close]");
    editor.send(b"\x1b");
    editor.expect_absent("[Switch]");
    editor.send(b"\x11");
    assert!(editor.wait().success());
    peer.send(b"\x11");
    assert!(peer.wait().success());
}

// ---- Coverage review: document ----

/// copytruncate keeps the retained text, starts the rewritten file's text on its own line
/// after an unterminated one, and Tab Details names the boundary.
#[test]
fn follow_survives_copytruncate() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("app.log");
    std::fs::write(&path, b"kept line\nunterminated tail").unwrap();
    let mut process = PtyChild::editor_with_args(
        Some("xterm-256color"),
        [std::ffi::OsStr::new("--follow"), path.as_os_str()],
    );
    process.expect_body("unterminated tail", support::timeout());
    process.expect_status("Waiting for more");
    // copytruncate: the rotated copy is made elsewhere, then the followed file is
    // truncated in place and the writer continues from offset zero.
    let mut file = File::options().write(true).open(&path).unwrap();
    file.set_len(0).unwrap();
    file.write_all(b"fresh\n").unwrap();
    drop(file);
    process.expect_body("fresh", support::timeout());
    let rows: Vec<String> = process.parser.screen().rows(0, 80).collect();
    assert!(
        !rows.iter().any(|row| row.contains("tailfresh")),
        "new text was joined to the retained partial line:\n{}",
        rows.join("\n")
    );
    process.expect_body("kept line", support::timeout());
    process.expect_body("unterminated tail", support::timeout());
    process.click_label("[Tabs]", 1);
    process.click_label("[Details]", 1);
    process.expect("Latest boundary: File truncated or rewritten");
    process.send(b"\x1b");
    process.expect(">Details<");
    // `>Details<` is still drawn beside Tab Details; wait for it to close.
    process.expect_absent("Tab Details");
    process.send(b"\x1b");
    process.expect_absent("┌ Tabs ");
    assert_eq!(std::fs::read(&path).unwrap(), b"fresh\n");
    process.send(b"\x11");
    process.expect("discard retained stream history");
    process.send(b"\x1b[Z\r");
    assert!(process.wait().success());
    process.assert_restored();
}

// ---- Coverage review: recovery ----

/// Start the editor in a PTY with only `profile` as its recovery state directory.
fn recovery_editor(profile: &std::path::Path) -> PtyChild {
    PtyChild::editor_with_state(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        Some(profile),
    )
}

/// Assert that `process` exited with status 1 after restoring the terminal and that the
/// diagnostic containing every `needle` follows the alternate-screen exit.
fn assert_profile_refused(process: &mut PtyChild, needles: &[&str]) {
    assert_eq!(process.wait().code(), Some(1));
    process.assert_restored();
    let output = String::from_utf8_lossy(&process.output).into_owned();
    let restored = output.rfind("\x1b[?1049l").unwrap_or(0);
    for needle in needles {
        let found = output.rfind(needle);
        assert!(
            found.is_some_and(|at| at >= restored),
            "missing {needle:?} after restoration in {output:?}"
        );
    }
}

/// D7: a profile root beneath a regular file names that root and changes nothing.
#[test]
fn unusable_profile_root_is_reported_after_restoration() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("regular");
    std::fs::write(&file, b"not a directory").unwrap();
    let profile = file.join("state");
    let mut process = recovery_editor(&profile);
    let expected = format!("Recovery profile at {} is unusable", profile.display());
    assert_profile_refused(&mut process, &["ede: ", &expected]);
    assert_eq!(std::fs::read(&file).unwrap(), b"not a directory");
}

/// D7: a torn or newer catalog is refused at startup and every byte is retained.
#[test]
fn damaged_catalog_is_refused_and_retained() {
    let state = tempfile::tempdir().unwrap();
    let profile = state.path().join("state");
    let mut first = recovery_editor(&profile);
    first.new_scratch();
    first.send(b"retained");
    first.expect_body("retained", support::timeout());
    first.send(b"\x11");
    assert!(first.wait().success());
    let catalog = profile.join("catalog");
    let original = std::fs::read(&catalog).unwrap();
    let mut future = original.clone();
    future[..8].copy_from_slice(b"EDECAT04");
    let truncated = original[..original.len() - 1].to_vec();
    for (bytes, message) in [
        (
            truncated,
            "Recovery catalog is damaged or truncated; existing data retained",
        ),
        (
            future,
            "Unsupported recovery catalog; existing data retained",
        ),
    ] {
        std::fs::write(&catalog, &bytes).unwrap();
        let mut process = recovery_editor(&profile);
        let root = format!("Recovery profile at {} is unusable", profile.display());
        assert_profile_refused(&mut process, &[&root, message]);
        assert_eq!(std::fs::read(&catalog).unwrap(), bytes);
    }
    std::fs::write(&catalog, &original).unwrap();
    let mut restored = recovery_editor(&profile);
    restored.expect_body("retained", support::timeout());
    restored.expect_ready();
    restored.send(b"\x11");
    assert!(restored.wait().success());
}

/// Editor-core F8: a window killed by SIGKILL or stopped by SIGTERM after a
/// scratch checkpoint is restored with the checkpointed text on relaunch.
#[test]
fn abnormal_exit_after_a_checkpoint_restores_the_scratch() {
    use nix::sys::signal::{Signal, kill};
    for signal in [Signal::SIGKILL, Signal::SIGTERM] {
        let state = tempfile::tempdir().unwrap();
        let profile = state.path().join("state");
        let config = state.path().join("config");
        std::fs::create_dir_all(config.join("ede")).unwrap();
        std::fs::write(
            config.join("ede/config.toml"),
            "[recovery]\ncheckpoint_interval_seconds = 1",
        )
        .unwrap();
        let mut first = PtyChild::editor_with_options(
            Some("xterm-256color"),
            std::iter::empty::<&str>(),
            Some(&profile),
            Some(&config),
            None,
        );
        first.new_scratch();
        first.send(b"checkpointed before exit");
        first.expect_body("checkpointed before exit", support::timeout());
        first.expect_status("Scratch checkpoint retained");
        // That notice can come from a checkpoint of only the keys read
        // first, so wait for one that holds the whole text.
        wait_for_published_checkpoint(&profile, b"checkpointed before exit");
        kill(first.editor_pid(), signal).unwrap();
        assert_eq!(first.wait().code(), Some(128 + signal as i32), "{signal}");
        if signal == Signal::SIGTERM {
            first.assert_restored();
        }
        let mut second = recovery_editor(&profile);
        second.expect_body("checkpointed before exit", support::timeout());
        second.expect_ready();
        second.send(b"\x11");
        assert!(second.wait().success(), "{signal}");
        second.assert_restored();
    }
}

/// Wait until a scratch object under the recovery `profile` holds `text`
/// and a catalog was published after it was written, so an abnormal exit
/// from then on restores that text.
///
/// An object is written in full and synced before it is renamed into place
/// and before the catalog that refers to it replaces the old one.
fn wait_for_published_checkpoint(profile: &std::path::Path, text: &[u8]) {
    fn files(directory: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                files(&path, found);
            } else {
                found.push(path);
            }
        }
    }
    let modified =
        |path: &std::path::Path| std::fs::metadata(path).and_then(|meta| meta.modified());
    let deadline = support::deadline();
    loop {
        let mut all = Vec::new();
        files(profile, &mut all);
        let written = all
            .iter()
            .filter(|path| {
                path.parent().and_then(|parent| parent.file_name()) == Some("objects".as_ref())
                    && !path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().contains("-stage-"))
                    && std::fs::read(path)
                        .is_ok_and(|bytes| bytes.windows(text.len()).any(|window| window == text))
            })
            .filter_map(|path| modified(path).ok())
            .max();
        let published = all
            .iter()
            .filter(|path| path.file_name() == Some("catalog".as_ref()))
            .filter_map(|path| modified(path).ok())
            .max();
        if let (Some(written), Some(published)) = (written, published)
            && published >= written
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "no published checkpoint holds {:?} under {}",
            String::from_utf8_lossy(text),
            profile.display()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

// ---- Coverage review: app-ui ----

/// Go To moves the caret to a line and cell counted from 1, refuses a
/// zero, and asks for a line number when the field is empty.
#[test]
fn go_to_line_and_cell_moves_caret() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("lines.txt");
    std::fs::write(&path, "first\nsecond line\nthird\n").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect_status("Ready");
    process.send(b"\x07");
    process.expect("Go to [±]line[:[±]cell] · 1–4");
    process.send(b"2:3\r");
    process.expect_absent("Go to [±]line");
    process.expect_status("Ln 2, Col 3");
    process.send(b"\x070\r");
    process.expect("Use LINE[:CELL]; ± for relative");
    process.send(b"\x1b");
    process.expect_absent("Go to [±]line");
    process.send(b"\x07\r");
    process.expect("Enter a line number");
    process.send(b"\x1b");
    process.expect_absent("Go to [±]line");
    process.expect_status("Ln 2, Col 3");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Syntax Theme marks the active theme, applies the chosen one and marks
/// it current the next time it opens.
#[test]
fn syntax_theme_picker_applies_and_marks_current() {
    let mut process = PtyChild::editor();
    process.expect("Ready");
    run_action(&mut process, "Highlighting", 1);
    process.expect("Syntax Theme — Enter to apply");
    process.expect("Dark (current)");
    process.send(b"\x1b[B\r");
    process.expect_absent("Syntax Theme — Enter to apply");
    run_action(&mut process, "Highlighting", 1);
    process.expect("Light (current)");
    process.expect_absent("Dark (current)");
    process.send(b"\x1b");
    process.expect_absent("Syntax Theme — Enter to apply");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Help scrolls with Down and Home and with the mouse wheel.
#[test]
fn help_scrolls_with_keys_and_wheel() {
    let mut process = PtyChild::editor();
    process.expect("Ready");
    process.send(b"\x1bOP");
    process.expect("Up/Down scroll help");
    process.send(b"\x1b[B");
    process.expect_absent("Up/Down scroll help");
    process.send(b"\x1b[H");
    process.expect("Up/Down scroll help");
    process.send(b"\x1b[<65;40;10M");
    process.expect_absent("Up/Down scroll help");
    process.send(b"\x1b[<64;40;10M");
    process.expect("Up/Down scroll help");
    process.send(b"\x1b");
    process.expect_absent("Up/Down scroll help");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// The picker's Up button lists the parent folder.
#[test]
fn picker_up_button_opens_the_parent() {
    let directory = tempfile::tempdir().unwrap();
    let child = directory.path().join("child");
    std::fs::create_dir(&child).unwrap();
    std::fs::write(child.join("inner.txt"), "inner").unwrap();
    std::fs::write(directory.path().join("sibling.txt"), "").unwrap();
    let mut process =
        PtyChild::editor_with_path(Some("xterm-256color"), Some(&child.join("inner.txt")));
    process.expect_body("inner", support::timeout());
    process.expect_ready();
    process.send(b"\x0f");
    process.expect("Open file");
    process.expect("> inner.txt");
    process.click_label("[Up]", 1);
    process.expect("sibling.txt");
    process.expect("child/");
    process.expect_absent("inner.txt ");
    process.send(b"\x1b");
    process.expect_absent("Open file");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// The Find field's caret moves by grapheme and the LF button inserts a
/// newline at it, so a query can span lines.
#[test]
fn find_field_caret_and_newline_buttons() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("lines.txt");
    std::fs::write(&path, "first\nsecond line\n").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect_status("Ready");
    process.send(b"\x06");
    process.expect(">Find:");
    process.send("firstsecond".as_bytes());
    process.expect("firstsecond");
    process.send(&b"\x1b[D".repeat(6));
    process.click_label("› Options", 1);
    process.expect("[LF]");
    process.click_label("[LF]", 1);
    process.expect("first\\nsecond");
    process.click_label("[Find]", 1);
    process.expect("1 of 1 match");
    process.click_label("[×]", 1);
    process.expect_absent("Find:");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Replace All over the current session changes both tabs; results from
/// two tabs with the same name are told apart by tab number.
#[test]
fn replace_all_current_session_across_two_tabs() {
    let directory = tempfile::tempdir().unwrap();
    let left = directory.path().join("a");
    let right = directory.path().join("b");
    for folder in [&left, &right] {
        std::fs::create_dir(folder).unwrap();
        std::fs::write(folder.join("same.txt"), "foo\n").unwrap();
    }
    let mut process = PtyChild::editor_with_args(
        Some("xterm-256color"),
        [left.join("same.txt"), right.join("same.txt")],
    );
    process.expect_status("Ready");
    process.send(b"\x08foo\tbar");
    process.expect("bar");
    process.click_label("› Options", 1);
    process.expect("[Current tab]");
    process.click_label("[Current tab]", 1);
    process.expect("Current session<");
    process.click_label("[Find]", 1);
    process.expect("1 of 2 matches");
    process.expect("same.txt #1");
    process.expect("same.txt #2");
    process.click_label("[Replace All]", 1);
    process.expect("Replace all — confirm scope");
    process.expect("Current session");
    process.send(b"\x1b[D\r");
    process.expect_absent("confirm scope");
    process.expect("2 changed documents");
    process.expect("Replaced · 1:1 same.txt #2");
    process.expect("* same.txt ×│* same.txt ×");
    process.expect_body("bar", support::timeout());
    for folder in [&left, &right] {
        let text = std::fs::read_to_string(folder.join("same.txt")).unwrap();
        assert_eq!(text, "foo\n", "Replace All does not save to disk");
    }
    process.send(b"\x11");
    process.expect_quit_confirmation("a/same.txt");
    process.send(b"\t\t\r");
    process.expect_quit_confirmation("b/same.txt");
    process.send(b"\t\t\r");
    assert!(process.wait().success());
    process.assert_restored();
}

// ---- Coverage review: folders and search ----

/// Open `name` from the folder panel (Ctrl+T, End selects the last row,
/// Enter opens it) and wait for its `body`.
fn open_last_row(process: &mut PtyChild, body: &str) {
    process.send(b"\x14");
    process.send(b"\x1b[F");
    process.send(b"\r");
    process.expect_body(body, support::timeout());
    // A tab still preparing makes a session search report itself
    // incomplete, so wait until it is ready.
    process.expect_status("Ready");
}

/// From a document, open Find & Replace, set the scope to Current session
/// and find `query`.
fn find_in_session(process: &mut PtyChild, query: &str) {
    // Ctrl+H opens Find & Replace on its Find field. Three rows down are
    // the options; Right expands them and the sixth is the scope.
    process.send(b"\x08");
    process.expect(">Find:");
    process.send(&b"\x1b[B".repeat(3));
    process.expect(">› Options");
    process.send(b"\x1b[C");
    process.send(&b"\x1b[B".repeat(6));
    process.expect(">Current tab<");
    process.send(b"\r");
    process.expect(">Current session<");
    process.send(&b"\x1b[A".repeat(9));
    process.expect(">Find:");
    process.send(query.as_bytes());
    process.send(b"\r");
}

/// Search Details for a folder search lists each unopened file with its
/// count and each reason files were skipped; Enter on an unopened file's
/// result opens it in a tab at the match.
#[test]
fn folder_search_details_list_files_and_skips_and_a_result_opens() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    std::fs::create_dir_all(folder.join("sub")).unwrap();
    std::fs::write(folder.join("sub/deep.txt"), "x needle needle\n").unwrap();
    std::fs::write(folder.join("a.txt"), "needle\n").unwrap();
    std::fs::write(folder.join("bin.dat"), b"needle\0").unwrap();
    std::fs::write(folder.join("latin.txt"), b"needle \xe9\n").unwrap();
    nix::unistd::mkfifo(&folder.join("pipe"), nix::sys::stat::Mode::S_IRUSR).unwrap();
    // Sorts last, so End selects it.
    std::fs::write(folder.join("zz.txt"), "zzz\n").unwrap();
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    process.expect("- zz.txt");
    open_last_row(&mut process, "zzz");
    find_in_session(&mut process, "needle");
    // No open tab matches, so no result is current yet.
    process.expect("3 matches in 2 unopened files; none in open tabs");
    process.expect("1:3 sub/deep.txt");
    process.expect("1:1 a.txt");

    process.click_label("[Summary]", 1);
    process.expect("Search Details");
    for line in [
        "sub/deep.txt · 2 matches",
        "a.txt · 1 match",
        "Skipped 1 file: binary",
        "Skipped 1 file: not UTF-8 text",
        "Skipped 1 file: not regular files",
    ] {
        process.expect(line);
    }
    process.send(b"\x1b");
    process.expect_absent("Search Details");

    // Closing returns to Summary. Tab moves to the first result; Enter
    // opens its file at the match.
    process.expect(">Summary<");
    process.send(b"\t");
    process.expect_absent(">Summary<");
    process.send(b"\r");
    process.expect("deep.txt ×");
    process.expect_status("Ln 1, Col 3");
    process.expect_body("x needle needle", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A folder whose session search takes a couple of seconds even unloaded
/// (about 6 million matches in 400 files of 105 KB), so a key sent once
/// "Searching" shows arrives while the walk is still running. `zz.txt`
/// sorts last and has no match.
fn slow_search_folder(folder: &std::path::Path) {
    grow_search_folder(folder, 400);
}

/// Make `folder` hold `files` files full of matches under `many/` (more
/// than it already holds), and `zz.txt` last in tree order.
fn grow_search_folder(folder: &std::path::Path, files: usize) {
    std::fs::create_dir_all(folder.join("many")).unwrap();
    let text = "needle ".repeat(15_000);
    for index in 0..files {
        let path = folder.join(format!("many/{index:05}.txt"));
        if !path.exists() {
            std::fs::write(path, &text).unwrap();
        }
    }
    std::fs::write(folder.join("zz.txt"), "zzz\n").unwrap();
}

/// Escape during a folder scan stops it, keeping the window and what was
/// found; the status and Search Details say it was cancelled.
#[test]
fn escape_cancels_a_running_folder_search() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    // No fixed corpus is slow enough on every host. When the scan finishes
    // before Escape reaches it (Escape then closes the finished window),
    // the folder grows fourfold and the search runs again.
    let mut files = 400;
    let mut process = loop {
        grow_search_folder(&folder, files);
        let mut process =
            PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
        process.expect("- zz.txt");
        open_last_row(&mut process, "zzz");
        find_in_session(&mut process, "needle");
        process.expect("Searching ");
        process.send(b"\x1b");
        let deadline = support::deadline();
        let cancelled = loop {
            process.drain();
            let screen = process.parser.screen().contents();
            // Escape usually lands in the folder scan, after the open tabs
            // were searched: `…; Folder search cancelled; …`. On a slow
            // host it can land while the tabs are still being searched; the
            // message then starts `Cancelled; N processed; …` and the window
            // border cuts off the folder part. Search Details, checked
            // below, states the folder cancellation in both cases.
            if screen.contains("Folder search cancelled; ")
                || screen.contains(" Cancelled; ") && screen.contains(" processed; ")
            {
                break true;
            }
            if !screen.contains("Find & Replace") {
                break false;
            }
            assert!(Instant::now() < deadline, "Escape did nothing: {screen}");
            thread::sleep(Duration::from_millis(5));
        };
        if cancelled {
            break process;
        }
        assert!(files < 400 * 64, "the scan always finished before Escape");
        process.send(b"\x11");
        assert!(process.wait().success());
        files *= 4;
    };
    // The window stays open; its border shows the start of the message.
    process.expect("Find & Replace");
    // Results still arriving can move the row under the pointer, so the
    // click is repeated until Search Details opens.
    process.click_label_until("[Summary]", "Search Details");
    // The notice follows the files found so far, which can fill the window.
    process.send(b"\x1b[F");
    process.expect("Folder search cancelled after ");
    process.send(b"\x1b");
    process.expect_absent("Search Details");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Quit while a folder scan runs ends ede normally, without waiting for
/// the walk, and restores the terminal.
#[test]
fn quit_during_a_folder_search_exits_cleanly() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    slow_search_folder(&folder);
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    process.expect("- zz.txt");
    open_last_row(&mut process, "zzz");
    find_in_session(&mut process, "needle");
    process.expect("Searching ");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Deleting a folder holding a file with unsaved edits asks a second time,
/// naming the file; Delete Anyway removes the folder from disk and the
/// file's tab keeps its edits, marked as having lost its file.
#[test]
fn folder_delete_with_unsaved_edits_asks_again_and_keeps_the_tab() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    std::fs::create_dir_all(folder.join("src")).unwrap();
    std::fs::write(folder.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(folder.join("README.md"), "readme\n").unwrap();
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    process.expect("- README.md");
    // Ctrl+T focuses the panel; Right expands `src`, Down selects main.rs.
    process.send(b"\x14");
    process.send(b"\x1b[C");
    process.expect("  - main.rs");
    process.send(b"\x1b[B\r");
    process.expect_body("fn main() {}", support::timeout());
    process.expect_status("Ln 1, Col 1");
    process.send(b"edit ");
    process.expect("* main.rs");

    // Back in the panel, Home selects `src` and Delete asks.
    process.send(b"\x14");
    process.send(b"\x1b[H");
    process.send(b"\x1b[3~");
    process.expect("1 file");
    process.send(b"\t");
    process.expect(">Delete<");
    process.send(b"\r");
    process.expect("Unsaved edits will be lost in 1 file:");
    process.expect("main.rs in src");
    process.expect(">Cancel<");
    assert!(folder.join("src/main.rs").exists(), "deleted before asking");
    process.send(b"\t");
    process.expect(">Delete Anyway<");
    process.send(b"\r");
    process.expect_deleted("Deleted src.");
    let deadline = support::deadline();
    while folder.join("src").exists() {
        assert!(Instant::now() < deadline, "src was not deleted");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(folder.join("README.md").exists());
    process.expect("! main.rs");
    process.expect_body("edit fn main() {}", support::timeout());
    process.send(b"\x11");
    process.expect_quit_confirmation("main.rs");
    process.send(b"\t\t\r");
    assert!(process.wait().success());
    process.assert_restored();
}

/// New Folder from the menu checks the name as it is typed, shows the file
/// system's refusal of an existing name under the field, and creates the
/// folder once the name is free.
#[test]
fn folder_panel_new_folder_shows_name_errors_inline() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("README.md"), "readme\n").unwrap();
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    process.expect("- README.md");
    // Ctrl+T focuses the panel; Alt+Right four times widens it by eight
    // columns, room for the messages under the field. Shift+F10 opens the
    // menu for the selection; Down and Enter pick New Folder.
    process.send(b"\x14");
    process.send(&b"\x1b[1;3C".repeat(4));
    process.expect("[Ren] [Del]  │");
    process.send(b"\x1b[21;2~");
    process.expect("New Folder");
    process.send(b"\x1b[B\r");
    process.expect_absent("New Folder");
    // The name is checked on Enter; the field stays open with the error.
    process.send(b"a/b");
    process.expect("> a/b");
    process.send(b"\r");
    process.expect("Names cannot contain /.");
    process.send(b"\x7f\x7f\x7fREADME.md\r");
    process.expect("README.md already exists.");
    assert!(folder.join("README.md").is_file());
    process.send(&b"\x7f".repeat(9));
    process.send(b"docs\r");
    process.expect_absent("already exists.");
    let deadline = support::deadline();
    while !folder.join("docs").is_dir() {
        assert!(Instant::now() < deadline, "docs was not created");
        thread::sleep(Duration::from_millis(5));
    }
    process.expect(" docs");
    assert!(!folder.join("a").exists());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Folder Options › Show hidden files (on by default) hides dot files when
/// cleared and shows them again when checked.
#[test]
fn folder_options_show_hidden_files() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join(".env"), "secret\n").unwrap();
    std::fs::write(folder.join("README.md"), "readme\n").unwrap();
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    process.expect("- README.md");
    process.expect("- .env");
    process.click_label("[⚙]", 1);
    // The first checkbox has the focus.
    process.expect("[x] Show hidden files");
    process.send(b"\r");
    process.expect("[ ] Show hidden files");
    process.expect_absent("- .env");
    process.expect("- README.md");
    process.send(b"\r");
    process.expect("[x] Show hidden files");
    process.expect("- .env");
    process.send(b"\x1b");
    process.expect_absent("Show hidden files");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A link back to a folder above it is marked `→ loop` and does not
/// expand; selecting a broken link says where it pointed.
#[test]
fn folder_panel_explains_loops_and_broken_links() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("README.md"), "readme\n").unwrap();
    std::os::unix::fs::symlink(".", folder.join("loop")).unwrap();
    std::os::unix::fs::symlink("missing.txt", folder.join("broken")).unwrap();
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    process.expect("> loop → loop");
    process.expect("- broken →");
    // Ctrl+T focuses the panel on the first row, the loop; Enter does not
    // expand it and says why.
    process.send(b"\x14\r");
    process.expect_status("loop leads back to a folder above it.");
    process.expect("> loop → loop");
    // Selecting the broken link says where it pointed.
    process.send(b"\x1b[B");
    process.expect_status("Broken link to missing.txt");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

// ---- Coverage review: editor-core ----

/// F5: Discard in a shared-scratch conflict drops this window's edits and
/// shows the winner's text; after a relaunch only the winner's text exists.
#[test]
fn shared_scratch_conflict_discard_keeps_only_the_winner() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("state");
    let launch = || {
        PtyChild::editor_with_state(
            Some("xterm-256color"),
            std::iter::empty::<&str>(),
            Some(&profile),
        )
    };
    let mut seed = launch();
    seed.new_scratch();
    seed.send(b"base");
    seed.expect_body("base", support::timeout());
    seed.send(b"\x11");
    assert!(seed.wait().success());
    let mut winner = launch();
    let mut peer = launch();
    for editor in [&mut winner, &mut peer] {
        editor.expect_body("base", support::timeout());
        editor.expect_status("Ready");
    }
    winner.send(b"-winner");
    winner.expect_body("base-winner", support::timeout());
    peer.send(b"-private");
    peer.expect_body("base-private", support::timeout());
    winner.send(b"\x11");
    assert!(winner.wait().success());
    peer.send(b"\x11");
    peer.expect("Keep as Separate Scratch");
    peer.click_label("[Discard]", 1);
    peer.expect_body("base-winner", support::timeout());
    peer.expect_absent("base-private");
    peer.send(b"\x11");
    assert!(peer.wait().success());
    peer.assert_restored();

    let mut reopened = launch();
    reopened.expect_body("base-winner", support::timeout());
    reopened.expect_absent("base-private");
    reopened.expect_absent("Untitled 2");
    reopened.expect_ready();
    reopened.send(b"\x11");
    assert!(reopened.wait().success());
}

/// F12: `--follow` of a missing file reports the file, opens no tab and
/// still exits cleanly; nothing is created at the path.
#[test]
fn follow_of_a_missing_file_reports_it_and_opens_no_tab() {
    // A short parent keeps the whole path on one dialog row (a macOS
    // temporary directory is long).
    let directory = tempfile::tempdir_in("/tmp").unwrap();
    let missing = directory.path().join("missing.log");
    let mut process = PtyChild::editor_with_args(
        Some("xterm-256color"),
        [std::ffi::OsStr::new("--follow"), missing.as_os_str()],
    );
    process.expect("No such file");
    process.expect("missing.log");
    process.send(b"\r");
    process.expect_absent("No such file");
    process.expect_status("No open tabs");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
    assert!(!missing.exists(), "following a missing file created it");
}

/// F12: stdin that is neither a terminal, a pipe nor a regular file
/// (`ede < /dev/null`) is refused with exit 1 before the terminal is
/// touched.
#[test]
fn null_device_stdin_is_refused_before_terminal_setup() {
    let mut process = redirected_editor(Stdio::from(File::open("/dev/null").unwrap()));
    process.expect_raw("interactive mode requires terminal, pipe, or regular-file stdin");
    assert_eq!(process.wait().code(), Some(1));
    assert_eq!(process.restored.clone().unwrap(), process.original);
    assert!(
        !process
            .output
            .windows(8)
            .any(|window| window == b"\x1b[?1049h"),
        "the refused launch entered the alternate screen"
    );
}

/// Run this test binary's `library_entry_point_child` under a PTY, in
/// `mode`, behind a shell that stays until the test has read the terminal
/// modes (macOS revokes a PTY once its session leader exits).
fn library_child(mode: &str, paths: &[&std::path::Path]) -> PtyChild {
    let mut command = Command::new("/bin/sh");
    command
        .args([
            "-c",
            r#"
"$@"
result=$?
printf '\nEDE_EXIT:%s\n' "$result"
read -r _completion
exit "$result"
"#,
            "ede-library-test",
        ])
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "library_entry_point_child",
            "--test-threads=1",
            "--nocapture",
        ])
        .env("EDE_LIBRARY_CHILD", mode)
        .env("EDE_LIBRARY_PATHS", std::env::join_paths(paths).unwrap());
    let mut process = PtyChild::spawn(command);
    process.keep_alive = true;
    process
}

/// F15: the library's public entry points run a whole session on the
/// caller's terminal and give it back as they found it: `run` starts with
/// no tabs, `run_with_status` shows the caller's messages, `run_with_path`
/// and `run_with_paths` open their files in order, any number of them.
#[test]
fn library_entry_points_run_a_session() {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("first.txt");
    let second = directory.path().join("second.txt");
    std::fs::write(&first, b"first text").unwrap();
    std::fs::write(&second, b"second text").unwrap();

    let mut process = library_child("run", &[]);
    process.expect_status("No open tabs");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();

    let trigger = directory.path().join("send-status");
    let mut process = library_child("status", &[&trigger]);
    process.expect_status("No open tabs");
    std::fs::write(&trigger, b"").unwrap();
    process.expect_status("Warning: hello from the caller");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();

    let mut process = library_child("path", &[&first]);
    process.expect_body("first text", support::timeout());
    process.expect_active_tab("first.txt");
    process.expect_ready();
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();

    let mut process = library_child("paths", &[&first, &second]);
    process.expect_body("first text", support::timeout());
    process.expect_active_tab("first.txt");
    process.expect("second.txt");
    process.expect_ready();
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();

    let mut process = library_child("many", &[&first]);
    process.expect_body("first text", support::timeout());
    process.expect_ready();
    process.send(b"\x1b[18~"); // Previous tab (F7).
    process.expect_active_tab("more-200.txt");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// The child half of `library_entry_points_run_a_session`: runs one entry
/// point and exits with its status. In `status` mode the one path is a
/// file whose creation tells it to send its message. Without `EDE_LIBRARY_CHILD` it does
/// nothing, so the ordinary suite passes over it.
#[test]
fn library_entry_point_child() {
    let Ok(mode) = std::env::var("EDE_LIBRARY_CHILD") else {
        return;
    };
    let paths: Vec<std::path::PathBuf> =
        std::env::split_paths(&std::env::var_os("EDE_LIBRARY_PATHS").unwrap_or_default())
            .filter(|path| !path.as_os_str().is_empty())
            .collect();
    let result = match mode.as_str() {
        "run" => ede::run(),
        "status" => {
            // Send once the parent has seen the first screen, so the
            // editor's own startup status does not replace the message.
            let (sender, inbox) = ede::status::mailbox();
            let trigger = paths[0].clone();
            thread::spawn(move || {
                while !trigger.exists() {
                    thread::sleep(Duration::from_millis(5));
                }
                sender
                    .try_send(ede::status::StatusMessage::new(
                        ede::status::Severity::Warning,
                        "hello from the caller",
                    ))
                    .unwrap();
            });
            ede::run_with_status(inbox)
        }
        "path" => ede::run_with_path(paths.into_iter().next()),
        "paths" => ede::run_with_paths(paths),
        "many" => {
            let folder = paths[0].parent().unwrap();
            let more = (1..=200).map(|n| folder.join(format!("more-{n}.txt")));
            let more: Vec<_> = more.collect();
            for path in &more {
                std::fs::write(path, b"more text").unwrap();
            }
            ede::run_with_paths([paths[0].clone()].into_iter().chain(more).collect())
        }
        other => panic!("unknown mode {other}"),
    };
    let code = match result {
        Ok(exit) => i32::from(exit.code),
        Err(failure) => {
            eprintln!("{failure}");
            i32::from(failure.code())
        }
    };
    std::process::exit(code);
}

// ---- Coverage review: platform ----

/// An editor on a large file with system copy on, with an OSC 52 frame for the
/// whole file started and nothing read since its first bytes. The file starts
/// with an unsaved `dirty ` edit.
fn large_copy_stalled_mid_frame(
    directory: &std::path::Path,
) -> (PtyChild, std::path::PathBuf, Pid) {
    let config = directory.join("ede");
    std::fs::create_dir(&config).unwrap();
    std::fs::write(
        config.join("config.toml"),
        "[clipboard]\ncopy_to_system = true\n",
    )
    .unwrap();
    let file = directory.join("clip.txt");
    // 2 MiB: far more than a PTY buffers, so the frame blocks.
    std::fs::write(&file, format!("{}\n", "x".repeat(1023)).repeat(2048)).unwrap();
    let mut process =
        PtyChild::editor_with_options(Some("xterm-256color"), [&file], None, Some(directory), None);
    process.expect_status("Ready");
    let pid = process.editor_pid();
    process.send(b"dirty ");
    process.expect_body("dirty xxx", support::timeout());
    process.send(b"\x01");
    process.expect_status("Ln 2049");
    process.reset_output();
    process.send(b"\x03");
    let deadline = support::deadline();
    let mut prefix = Vec::new();
    while !prefix.ends_with(b"\x1b]52;") {
        let mut byte = [0];
        match process.master.read(&mut byte) {
            Ok(1) => prefix.push(byte[0]),
            Ok(_) => thread::sleep(Duration::from_millis(1)),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(1));
            }
            Err(error) => panic!("PTY read: {error}"),
        }
        assert!(Instant::now() < deadline, "clipboard frame did not begin");
    }
    process.parser.process(&prefix);
    (process, file, pid)
}

/// Read and parse terminal output without keeping it, until the status row
/// shows `text`. Large clipboard frames exceed what `PtyChild::drain` keeps.
fn parse_until_status(process: &mut PtyChild, text: &str) {
    let deadline = support::deadline();
    let mut bytes = vec![0; 64 * 1024];
    loop {
        match process.master.read(&mut bytes) {
            Ok(count) if count > 0 => process.parser.process(&bytes[..count]),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let row = process.parser.screen().rows(0, ALL_COLUMNS).last().unwrap();
                if row.contains(text) {
                    return;
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => panic!("PTY read: {error}"),
        }
        assert!(
            Instant::now() < deadline,
            "missing status {text:?}: {}",
            process.parser.screen().contents()
        );
    }
}

/// D5: a terminal that stops reading in the middle of a system copy does not
/// end ede. The copy is cancelled, the screen comes back when the terminal
/// reads again, the status says why, and unsaved edits are kept and saved.
#[test]
fn a_stalled_terminal_copy_is_cancelled_and_editing_continues() {
    let directory = tempfile::tempdir().unwrap();
    let (mut process, file, pid) = large_copy_stalled_mid_frame(directory.path());
    // The terminal reads nothing for longer than ede's stall limit (1 s).
    thread::sleep(Duration::from_millis(2500));
    assert!(kill(pid, None).is_ok(), "the stalled copy ended the editor");
    parse_until_status(
        &mut process,
        "Terminal copy failed: terminal not keeping up",
    );
    let row = process.parser.screen().rows(0, ALL_COLUMNS).last().unwrap();
    assert!(row.contains("Copied internally"), "{row}");
    process.reset_output();
    process.send(b"\x13");
    process.expect_status("Saved");
    assert!(std::fs::read(&file).unwrap().starts_with(b"dirty xxx"));
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// D5: a termination signal that arrives while the terminal is stalled in the
/// middle of a system copy still ends ede with the signal's status and
/// restores the terminal settings, once the terminal reads again. (Whether ede
/// was still waiting to cancel the frame or already drawing is up to the
/// kernel's buffering; both must end the same way.)
#[test]
fn a_stalled_terminal_copy_still_honours_termination_signals() {
    for signal in [Signal::SIGTERM, Signal::SIGHUP] {
        let directory = tempfile::tempdir().unwrap();
        let (mut process, _, pid) = large_copy_stalled_mid_frame(directory.path());
        // Past the stall limit, so the frame has been given up.
        thread::sleep(Duration::from_millis(1500));
        assert!(kill(pid, None).is_ok(), "the stalled copy ended the editor");
        kill(pid, signal).unwrap();
        let deadline = support::deadline();
        let mut bytes = vec![0; 64 * 1024];
        while kill(pid, None).is_ok() {
            assert!(Instant::now() < deadline, "signal did not stop the editor");
            match process.master.read(&mut bytes) {
                Ok(count) => process.parser.process(&bytes[..count]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) if error.raw_os_error() == Some(libc::EIO) => break,
                Err(error) => panic!("PTY read: {error}"),
            }
        }
        assert_eq!(process.wait().code(), Some(128 + signal as i32));
        assert_eq!(process.restored.as_ref().unwrap(), &process.original);
    }
}

/// ede under the usual job-control wrapper on a terminal that starts at
/// `width` × `height`, either of which may be zero. With `input`, ede reads
/// that descriptor as piped stdin, as `redirected_editor` does.
fn sized_editor(
    width: u16,
    height: u16,
    input: Option<Stdio>,
    config: &std::path::Path,
) -> PtyChild {
    let mut command = Command::new("/bin/sh");
    let script = if input.is_some() {
        // As in redirected_editor: keep only the tty open in the wrapper.
        r#"
exec 3<&0 0</dev/tty
"$1" <&3 3<&- &
pid=$!
printf 'EDE_PID:%s\n' "$pid"
exec 3<&-
wait "$pid"
result=$?
printf '\nEDE_EXIT:%s\n' "$result"
read -r _completion
exit "$result"
"#
    } else {
        r#"
# shellcheck disable=SC2016
/bin/sh -c 'printf "EDE_PID:%s\n" "$$"; exec "$1"' ede-child "$1"
result=$?
printf '\nEDE_EXIT:%s\n' "$result"
read -r _completion
exit "$result"
"#
    };
    command
        .args([
            if input.is_some() { "-c" } else { "-ic" },
            script,
            "ede-sized-test",
            env!("CARGO_BIN_EXE_ede"),
        ])
        .env("XDG_CONFIG_HOME", config);
    let mut process = PtyChild::spawn_sized(&mut command, input, width, height);
    process.keep_alive = true;
    process
}

/// A pipe for `sized_editor`'s piped stdin: the read end and the write end.
fn stdin_pipe() -> (Stdio, File) {
    use nix::fcntl::{FcntlArg, FdFlag, fcntl};
    let (reader, writer) = nix::unistd::pipe().unwrap();
    for fd in [&reader, &writer] {
        fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).unwrap();
    }
    (Stdio::from(reader), File::from(writer))
}

/// F13 (and a defect it found): a terminal that briefly reports no rows or
/// columns, as some do while resizing or minimized, or a single cell, does
/// not end ede, whether stdin is the terminal or a pipe. Input typed at each
/// size is kept, and once the terminal has a real size again the document is
/// drawn as before.
#[test]
fn zero_and_tiny_terminal_sizes_keep_the_editor_running() {
    for piped in [false, true] {
        let config = tempfile::tempdir().unwrap();
        let mut process = if piped {
            let (input, mut writer) = stdin_pipe();
            let mut process = sized_editor(80, 24, Some(input), config.path());
            writer.write_all(b"sized text").unwrap();
            drop(writer);
            process.expect("Editable scratch");
            process.expect_ready();
            process.send(b"\x1b[F");
            process
        } else {
            let mut process = sized_editor(80, 24, None, config.path());
            process.new_scratch();
            process.send(b"sized text");
            process
        };
        process.expect_body("sized text", support::timeout());
        let start = process.output.len();
        for (key, (width, height)) in
            ["0", "1", "2", "3"]
                .into_iter()
                .zip([(0, 0), (1, 1), (80, 0), (0, 24)])
        {
            process.resize_observed(width, height);
            process.send(key.as_bytes());
        }
        process.resize_observed(80, 24);
        // The last key is drawn before the barrier. Otherwise the first frame
        // at full size could be taken for the barrier's own, and the size
        // change back unseen. The barrier's resizes redraw the whole screen.
        process.expect_body("3", support::timeout());
        process.barrier();
        // Leaving the alternate screen is the first sign of ede ending.
        assert!(
            !process.output[start..]
                .windows(8)
                .any(|window| window == b"\x1b[?1049l"),
            "a tiny size ended the editor (piped: {piped})\n{}",
            process.transcript()
        );
        process.expect_body("sized text0123", support::timeout());
        process.send(b"\x11");
        assert!(process.wait().success(), "piped: {piped}");
        process.assert_restored();
    }
}

/// F13: ede started on a terminal that reports no cells yet takes over the
/// terminal and draws once the terminal has a size, with stdin from the
/// terminal or from a pipe that is still being written.
#[test]
fn an_editor_started_with_no_terminal_cells_draws_once_sized() {
    for piped in [false, true] {
        let config = tempfile::tempdir().unwrap();
        let (mut process, writer) = if piped {
            let (input, mut writer) = stdin_pipe();
            let process = sized_editor(0, 0, Some(input), config.path());
            writer.write_all(b"started small\n").unwrap();
            (process, Some(writer))
        } else {
            (sized_editor(0, 0, None, config.path()), None)
        };
        process.expect_raw("\x1b[?1049h");
        process.resize(80, 24);
        if let Some(writer) = writer {
            process.expect_body("started small", support::timeout());
            drop(writer);
            process.expect("Editable scratch");
        } else {
            process.expect("New Scratch");
        }
        process.expect_ready();
        process.send(b"\x11");
        assert!(process.wait().success(), "piped: {piped}");
        process.assert_restored();
    }
}

/// An interactive job-control shell on the PTY, with `$EDE` naming the
/// executable, waiting at its first prompt.
fn job_control_shell(config: &std::path::Path) -> PtyChild {
    let mut command = Command::new("/bin/sh");
    command
        .arg("-i")
        .env("EDE", env!("CARGO_BIN_EXE_ede"))
        .env("XDG_CONFIG_HOME", config)
        .env("ENV", "/dev/null");
    let mut shell = PtyChild::spawn(command);
    shell.expect_raw("EDE_TEST_PROMPT> ");
    // macOS's sh is bash, whose interactive history expansion would read the
    // `!` of `$!` as an event; dash has no such option and ignores the error.
    shell.reset_output();
    shell.send(b"set +H 2>/dev/null; :\n");
    // The prompt after the command's own line, not the one before it.
    let deadline = support::deadline();
    while !(shell.output.contains(&b'\n') && shell.output.ends_with(b"EDE_TEST_PROMPT> ")) {
        assert!(Instant::now() < deadline, "{}", shell.transcript());
        shell.drain();
        thread::sleep(Duration::from_millis(2));
    }
    shell.reset_output();
    shell
}

/// F13: `ede &` from a job-control shell stops when it reaches for the
/// terminal instead of drawing over the shell, then runs normally after
/// `fg` and leaves the terminal settings as the shell had them.
#[test]
fn a_background_launch_waits_for_fg_and_then_runs() {
    let config = tempfile::tempdir().unwrap();
    let mut shell = job_control_shell(config.path());
    shell.send(b"saved=$(stty -g); \"$EDE\" &\n");
    shell.expect_raw("EDE_TEST_PROMPT> ");
    let deadline = support::deadline();
    loop {
        let start = shell.output.len();
        shell.send(b"jobs\n");
        // The prompt that follows the job list, not an earlier one.
        let prompt_by = support::deadline();
        while !shell.output[start..].ends_with(b"EDE_TEST_PROMPT> ") {
            assert!(Instant::now() < prompt_by, "{}", shell.transcript());
            shell.drain();
            thread::sleep(Duration::from_millis(2));
        }
        let jobs = String::from_utf8_lossy(&shell.output[start..]).into_owned();
        if jobs.contains("Stopped") {
            break;
        }
        assert!(Instant::now() < deadline, "ede did not stop: {jobs}");
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !shell
            .output
            .windows(8)
            .any(|window| window == b"\x1b[?1049h"),
        "a background ede drew on the terminal"
    );
    shell.send(b"fg\n");
    shell.expect("New Scratch");
    shell.expect_ready();
    shell.reset_output();
    shell.send(b"\x11");
    shell.expect_raw("EDE_TEST_PROMPT> ");
    // The quotes keep the marker out of the echoed command line.
    shell.send(b"[ \"$(stty -g)\" = \"$saved\" ] && echo SETTINGS\"_\"KEPT\n");
    shell.expect_raw("SETTINGS_KEPT");
    shell.send(b"exit\n");
    assert!(shell.wait().success());
}

/// F13: piped input to ede started in the background is refused with a
/// message, before ede touches the terminal, rather than stopping or
/// drawing over the shell.
#[test]
fn piped_input_to_a_background_launch_is_refused() {
    let config = tempfile::tempdir().unwrap();
    let mut shell = job_control_shell(config.path());
    shell.reset_output();
    // The quotes keep the marker out of the echoed command line.
    shell.send(b"echo data | \"$EDE\" & wait $!; echo \"EDE_\"\"STATUS:$?.\"\n");
    shell.expect_raw("EDE_STATUS:1.");
    let output = String::from_utf8_lossy(&shell.output).into_owned();
    assert!(
        output.contains(
            "piped input requires a foreground controlling terminal: \
             controlling terminal is not in the foreground"
        ),
        "{output}"
    );
    assert!(
        !shell
            .output
            .windows(8)
            .any(|window| window == b"\x1b[?1049h"),
        "a background ede drew on the terminal"
    );
    shell.send(b"exit\n");
    assert!(shell.wait().success());
}

// ---- Coverage review: leftovers ----

/// N2: piped input that ends while the document area has no rows (a tiny
/// terminal) is drawn once the terminal is full size again, without a key.
///
/// Nothing is drawn at these sizes, so the end of input cannot be observed
/// there; several observed resizes at each size give the editor time to see
/// it first. If it sees it later the test passes without testing the case;
/// `editor::streams::tests::a_capture_ending_at_zero_rows_shows_its_text_after_the_resize`
/// and `runtime::tests::editor_geometry_has_no_rows_while_the_window_is_too_small`
/// cover it deterministically.
#[test]
fn piped_input_ending_at_a_tiny_size_is_drawn_after_the_resize() {
    for (width, height) in [(30, 5), (0, 0), (1, 1), (80, 0)] {
        let config = tempfile::tempdir().unwrap();
        let (input, mut writer) = stdin_pipe();
        let mut process = sized_editor(80, 24, Some(input), config.path());
        writer.write_all(b"first line\n").unwrap();
        process.expect_body("first line", support::timeout());
        process.resize_observed(width, height);
        drop(writer);
        for _ in 0..20 {
            process.resize_observed(width, height);
        }
        process.resize_observed(80, 24);
        process.expect_status("Editable scratch");
        // The barrier's resizes redraw the whole screen at full size.
        process.barrier();
        process.expect_body("first line", support::timeout());
        process.send(b"\x11");
        assert!(process.wait().success(), "{width}x{height}");
        process.assert_restored();
    }
}

/// app-ui gap 2: a Tab read while the window is too small for the unsaved
/// changes dialog leaves its focus on Cancel, so Enter at full size cancels
/// the quit and saves nothing. The barrier proves the Tab was handled at
/// 20x4 before the resize back.
#[test]
fn tab_at_a_tiny_size_keeps_the_quit_confirmation_on_cancel() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("original.txt");
    std::fs::write(&file, "original").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&file));
    process.expect_status("Ready");
    process.send(b"edited ");
    process.expect_body("edited original", support::timeout());
    process.send(b"\x11");
    process.expect("Unsaved changes");
    process.expect(">Cancel<");
    process.resize_observed(20, 4);
    // Drawn before the barrier, or this frame could be taken for its first
    // one and the size after it change back unseen.
    process.expect("Resize to 40x8");
    process.send(b"\t");
    process.barrier();
    process.resize_observed(80, 24);
    process.expect("Unsaved changes");
    process.expect(">Cancel<");
    process.send(b"\r");
    process.expect_absent("Unsaved changes");
    process.expect_body("edited original", support::timeout());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "original");
    process.send(b"\x11");
    process.expect("Unsaved changes");
    process.send(b"\t\t\r");
    assert!(process.wait().success());
    process.assert_restored();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "original");
}

/// app-ui gap 10: a drag past the right edge scrolls the view right, and a
/// drag into the folder panel scrolls it back left, without more motion.
///
/// SGR mouse reports can carry a column beyond the window, as terminals
/// send while the button is held outside it. The document starts at the
/// window's first column without a folder panel, so the panel is the only
/// place to the left of the text.
#[test]
fn workspace_drag_autoscrolls_sideways_past_both_edges() {
    let root = tempfile::tempdir().unwrap();
    let state = root.path().join("state");
    let folder = root.path().join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let text = format!("<start>{}<end>\n", "-".repeat(150));
    std::fs::write(folder.join("long.txt"), &text).unwrap();
    let mut process = PtyChild::editor_with_state(Some("xterm-256color"), [&folder], Some(&state));
    process.expect("- long.txt");
    // An empty match waits only until settings have loaded and keys are read.
    process.expect_status("");
    // Ctrl+T focuses the panel and Enter opens its only file.
    process.send(b"\x14\r");
    process.expect_body("<start>", support::timeout());
    // The text is drawn first as a read-only preview, which takes no input;
    // "Ready" says the file has finished opening, so one click lands.
    process.expect_status("Ready");
    let (row, column) = process.label_position("start>");
    process.send(format!("\x1b[<0;{column};{row}M\x1b[<0;{column};{row}m").as_bytes());
    process.expect_status("Ln 1, Col 2");
    process.send(format!("\x1b[<0;{column};{row}M\x1b[<32;95;{row}M").as_bytes());
    process.expect_body("<end>", support::timeout());
    process.expect_absent("<start>");
    process.send(format!("\x1b[<32;1;{row}M").as_bytes());
    process.expect_body("<start>", support::timeout());
    process.send(format!("\x1b[<0;1;{row}m").as_bytes());
    process.expect_status("Ln 1, Col 1");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
    assert_eq!(
        std::fs::read_to_string(folder.join("long.txt")).unwrap(),
        text
    );
}

/// app-ui gap 11: F6 moves keyboard focus onto the tab strip, where the
/// focused tab is underlined; Enter switches to it, and Enter on its ×
/// closes it.
///
/// Each F6 is followed by a barrier, so the screen checked afterwards was
/// drawn after the key was handled.
#[test]
fn keyboard_switches_and_closes_a_tab_from_the_strip() {
    let root = tempfile::tempdir().unwrap();
    let one = root.path().join("one.txt");
    let two = root.path().join("two.txt");
    std::fs::write(&one, "first file\n").unwrap();
    std::fs::write(&two, "second file\n").unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [&one, &two],
        None,
        Some(root.path()),
        None,
    );
    process.expect_status("Ln 1, Col 1");
    process.expect_body("first file", support::timeout());
    // Whether the `width` cells from `offset` after `label` are underlined.
    let underlined = |process: &PtyChild, label: &str, offset: usize, width: usize| {
        process.find_label(label).is_some_and(|(row, column)| {
            let screen = process.parser.screen();
            (column + offset..column + offset + width).all(|column| {
                screen
                    .cell(row as u16 - 1, column as u16 - 1)
                    .is_some_and(vt100::Cell::underline)
            })
        })
    };
    let focus = |process: &mut PtyChild, label: &str, offset: usize, width: usize| {
        for _ in 0..40 {
            process.send(b"\x1b[17~");
            process.barrier();
            if underlined(process, label, offset, width) {
                return;
            }
        }
        panic!(
            "F6 never focused {label:?}: {}",
            process.parser.screen().contents()
        );
    };
    focus(&mut process, "two.txt", 0, 7);
    process.send(b"\r");
    process.expect_body("second file", support::timeout());
    // The strip draws a tab's × one cell after its name.
    focus(&mut process, "one.txt ×", 8, 1);
    assert!(!underlined(&process, "one.txt", 0, 7));
    process.send(b"\r");
    process.expect_absent("one.txt");
    process.expect_body("second file", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

// ---- Working files in the profile, and exit cleanup ----

/// Everything directly in `directory`; nothing when it does not exist.
fn entries(directory: &std::path::Path) -> Vec<std::path::PathBuf> {
    match std::fs::read_dir(directory) {
        Ok(entries) => entries.map(|entry| entry.unwrap().path()).collect(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("{}: {error}", directory.display()),
    }
}

/// The folder of every Instance `profile` knows, running or left behind.
fn instance_folders(profile: &std::path::Path) -> Vec<std::path::PathBuf> {
    entries(&profile.join("instances"))
}

/// An ede that has followed a file or read Stdin has left nothing of its own in
/// `profile`. It gives its last work 250 ms, which a very slow disk can exceed, and
/// ends without it then. Only after an end that took so long (`took`) may something be
/// left, and the next start removes that.
fn expect_no_instance_left(profile: &std::path::Path, took: Duration, what: &str) {
    let left = instance_folders(profile);
    if left.is_empty() {
        return;
    }
    assert!(
        took >= Duration::from_millis(250),
        "{what}: ended after {took:?} and left {left:?}"
    );
    let mut next = PtyChild::editor_with_state(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        Some(profile),
    );
    next.expect_status("No open tabs");
    wait_until(&mut next, "the next start left the folder", || {
        left.iter().all(|folder| !folder.exists())
    });
    next.send(b"\x11");
    assert!(next.wait().success(), "{what}");
    assert_eq!(instance_folders(profile), Vec::<std::path::PathBuf>::new());
}

/// The document folders (`ede-` and random characters) of every Instance of
/// `profile`.
fn document_folders(profile: &std::path::Path) -> Vec<std::path::PathBuf> {
    instance_folders(profile)
        .iter()
        .flat_map(|instance| entries(&instance.join("work")))
        .filter(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.starts_with("ede-")
        })
        .collect()
}

/// Check that nobody but the user can enter `folder` or read what is in it.
/// ede removes files while this looks at them; those are passed over.
fn assert_private(folder: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(folder).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode, 0o700, "{}", folder.display());
    for path in entries(folder) {
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.is_dir() {
            assert_private(&path);
        } else {
            let mode = metadata.permissions().mode() & 0o7777;
            assert_eq!(mode, 0o600, "{}", path.display());
        }
    }
}

/// The regular files that process `pid` has open. A file without a name,
/// such as a paste being received, still shows the folder it was made in.
#[cfg(target_os = "linux")]
fn open_files(pid: Pid) -> Vec<std::path::PathBuf> {
    entries(std::path::Path::new(&format!("/proc/{pid}/fd")))
        .iter()
        .filter(|descriptor| {
            // Follows the link to the open file itself, deleted or not.
            std::fs::metadata(descriptor).is_ok_and(|metadata| metadata.is_file())
        })
        .filter_map(|descriptor| std::fs::read_link(descriptor).ok())
        .collect()
}

/// Wait until `ready`, taking in the editor's output meanwhile.
#[track_caller]
fn wait_until(process: &mut PtyChild, what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = support::deadline();
    while !ready() {
        process.drain();
        assert!(
            Instant::now() < deadline,
            "{what}: {}",
            process.parser.screen().contents()
        );
        thread::sleep(Duration::from_millis(2));
    }
}

/// One running editor, its profile, and the folder with the files it opens.
struct WorkingFiles<'a> {
    profile: &'a std::path::Path,
    /// Every regular file the editor has open is in here or in the profile.
    files: &'a std::path::Path,
}

impl WorkingFiles<'_> {
    /// Check that `process` made nothing in the system's temporary folder and
    /// that its working files are private. On Linux, also check every file it
    /// has open, and return how many of its working files have no name: the
    /// paste being received and the list of a search.
    #[track_caller]
    fn check(&self, process: &PtyChild) -> usize {
        let temporary = process.temporary.as_ref().unwrap().path();
        assert_eq!(entries(temporary), Vec::<std::path::PathBuf>::new());
        let instances = instance_folders(self.profile);
        let [instance] = instances.as_slice() else {
            panic!("expected one Instance: {instances:?}");
        };
        let work = instance.join("work");
        assert_private(&work);
        #[cfg(target_os = "linux")]
        {
            let mut unnamed = 0;
            for path in open_files(process.editor_pid()) {
                assert!(
                    path.starts_with(self.profile) || path.starts_with(self.files),
                    "open outside the profile: {}",
                    path.display()
                );
                unnamed += usize::from(path.parent() == Some(&work));
            }
            unnamed
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = self.files;
            0
        }
    }

    /// Wait until `process` has a working file without a name.
    #[track_caller]
    fn expect_unnamed(&self, process: &mut PtyChild, what: &str) {
        if !cfg!(target_os = "linux") {
            return;
        }
        let deadline = support::deadline();
        while self.check(process) == 0 {
            process.drain();
            assert!(Instant::now() < deadline, "{what} never got a file");
            thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Everything ede writes for its own use while it runs is in its Instance's
/// folder inside the profile, private to the user, and gone after Quit. The
/// system's temporary folder stays empty throughout. Covers opened, refreshed,
/// replaced and saved files, a followed file, an HTTP Tab, a search's result
/// list, and a paste that starts before the profile is open.
#[test]
fn working_files_stay_in_the_profile() {
    use nix::fcntl::{Flock, FlockArg};
    let root = tempfile::tempdir().unwrap();
    // The kernel reports open files by their real path.
    let root = root.path().canonicalize().unwrap();
    let profile = root.join("state");
    let files = root.join("files");
    let config = root.join("config");
    std::fs::create_dir(&files).unwrap();
    std::fs::create_dir_all(config.join("ede")).unwrap();
    std::fs::write(
        config.join("ede/config.toml"),
        "[remote]\nenabled = true\n\n[remote.http]\nallowed_domains = ['127.0.0.1']\n",
    )
    .unwrap();
    let one = files.join("one.txt");
    let two = files.join("two.txt");
    let log = files.join("app.log");
    std::fs::write(&one, "apple one\n").unwrap();
    std::fs::write(&two, "apple two\n").unwrap();
    std::fs::write(&log, "apple log\n").unwrap();
    let port = serve_once_per_connection(b"apple page\n", "text/plain");
    let url = format!("http://127.0.0.1:{port}/page.txt");
    let launch = |args: &[&std::ffi::OsStr]| {
        PtyChild::editor_with_options(
            Some("xterm-256color"),
            args,
            Some(&profile),
            Some(&config),
            None,
        )
    };
    let mut first = launch(&[]);
    first.expect_status("No open tabs");
    first.send(b"\x11");
    assert!(first.wait().success());
    let names = |directory: &std::path::Path| {
        let mut names: Vec<_> = entries(directory)
            .iter()
            .map(|path| path.file_name().unwrap().to_owned())
            .collect();
        names.sort();
        names
    };
    let left_by_first = names(&profile);

    // While the profile's lock is held, ede cannot open the profile, and so
    // has no folder yet when the paste starts.
    let lock = File::open(profile.join("registry.lock")).unwrap();
    let lock = Flock::lock(lock, FlockArg::LockExclusive).unwrap();
    let mut process = launch(&[one.as_os_str(), two.as_os_str()]);
    let working = WorkingFiles {
        profile: &profile,
        files: &files,
    };
    process.expect_ready();
    process.send(b"\x1b[200~");
    process.barrier();
    process.send(b"early ");
    process.expect_input_read();
    let temporary = process.temporary.as_ref().unwrap().path().to_owned();
    assert_eq!(instance_folders(&profile), Vec::<std::path::PathBuf>::new());
    assert_eq!(entries(&temporary), Vec::<std::path::PathBuf>::new());
    drop(lock.unlock().unwrap());
    wait_until(&mut process, "the profile never opened", || {
        instance_folders(&profile)
            .iter()
            .any(|instance| instance.join("work").exists())
    });
    working.expect_unnamed(&mut process, "the early paste");
    process.send(&[b'p'; 100 << 10]);
    working.check(&process);
    process.send(b"\x1b[201~");
    // No Tab was open when this paste started, so ede refuses it, as before.
    // By then it has also closed the paste's file, and takes another paste.
    process.expect_status("Paste requires editor or path field focus");
    process.expect_body("apple one", support::timeout());
    process.expect_status("Ln 1, Col 1 ");

    // A paste of more than the reader's 64 KiB buffer, into a loaded file.
    process.send(b"\x1b[200~");
    process.send(&b"pasted line\n".repeat(20 << 10));
    working.expect_unnamed(&mut process, "the paste");
    process.send(b"PASTE_END\x1b[201~");
    process.expect_body("PASTE_ENDapple one", support::timeout());
    process.send(b"\x13");
    process.expect_status("Saved");
    working.check(&process);

    // Refresh, HTTP and Follow.
    process.send(b"\x1b[19~");
    process.expect_body("apple two", support::timeout());
    process.expect_status("Ready");
    std::fs::write(&two, "apple two\napple again\n").unwrap();
    process.expect_body("apple again", support::timeout());
    run_action(&mut process, "File", 2);
    process.send(url.as_bytes());
    process.send(b"\r");
    process.expect_body("apple page", support::timeout());
    run_action(&mut process, "Streams", 0);
    process.expect("Follow file");
    process.send(b"\t\x01");
    process.send(log.as_os_str().as_encoded_bytes());
    process.send(b"\r");
    process.expect_body("apple log", support::timeout());
    process.expect_status("Waiting for more");
    working.check(&process);

    // The result list of a search, then Replace All over several Tabs.
    process.click_label("two.txt", 1);
    process.expect_body("apple two", support::timeout());
    process.send(b"\x08apple\tpear");
    process.expect("pear");
    process.click_label("› Options", 1);
    process.click_label("[Current tab]", 1);
    process.expect("Current session<");
    process.click_label("[Find]", 1);
    // The count is final only once the whole Session has been searched.
    process.expect(" of 5 matches");
    working.expect_unnamed(&mut process, "the result list");
    process.click_label("[Replace All]", 1);
    process.expect("Replace all — confirm scope");
    process.send(b"\x1b[D\r");
    process.expect_absent("confirm scope");
    process.expect("2 changed documents");
    working.check(&process);
    process.send(b"\x1b");
    process.expect_absent("Options");
    // Replace All leaves either file on screen, and ede takes no Save until a
    // clicked Tab is on screen. Coming from a third Tab, its text shows when.
    process.barrier();
    process.click_label("page.txt", 1);
    process.expect_body("apple page", support::timeout());
    process.click_label("two.txt", 1);
    process.expect_body("pear two", support::timeout());
    process.send(b"\x13");
    // `* two.txt` becomes `*↑ two.txt` while the file is written, so only the
    // name without a mark says that it is saved.
    process.expect("│two.txt ×");
    // The names in the strip have moved. A click on the old frame is ignored.
    process.barrier();
    process.click_label("one.txt", 1);
    process.expect_body("pear one", support::timeout());
    process.send(b"\x13");
    process.expect("│one.txt ×");
    working.check(&process);
    assert_eq!(
        std::fs::read_to_string(&two).unwrap(),
        "pear two\npear again\n"
    );
    let saved = std::fs::read_to_string(&one).unwrap();
    assert!(saved.ends_with("PASTE_ENDpear one\n"));

    process.send(b"\x11");
    process.expect("discard retained stream history");
    let quit = Instant::now();
    process.send(b"\x1b[Z\r");
    assert!(process.wait().success());
    let took = quit.elapsed();
    process.assert_restored();
    assert_eq!(entries(&temporary), Vec::<std::path::PathBuf>::new());
    expect_no_instance_left(&profile, took, "a followed file and others");
    let mut left = names(&profile);
    // Saving a file makes this lock, as in earlier versions.
    left.retain(|name| name != "file-save.lock");
    assert_eq!(left, left_by_first);
}

/// Text read from a pipe is kept in the profile as well, while the producer
/// still writes and after its end.
#[test]
fn piped_input_is_kept_in_the_profile() {
    let (mut process, mut producer) = piped_editor();
    let root = process._state_root.as_ref().unwrap().path();
    let root = root.canonicalize().unwrap();
    let profile = root.join("state");
    let temporary = process.temporary.as_ref().unwrap().path().to_owned();
    let working = WorkingFiles {
        profile: &profile,
        files: &root,
    };
    producer.write_all(b"piped apple\n").unwrap();
    process.expect_body("piped apple", support::timeout());
    working.check(&process);
    assert_eq!(document_folders(&profile).len(), 1);
    producer.write_all(b"last line\n").unwrap();
    drop(producer);
    process.expect_status("Editable scratch");
    process.expect_body("last line", support::timeout());
    process.send(b"typed");
    process.expect_body("typed", support::timeout());
    working.check(&process);
    let quit = Instant::now();
    process.send(b"\x11");
    assert!(process.wait().success());
    let took = quit.elapsed();
    process.assert_restored();
    assert_eq!(entries(&temporary), Vec::<std::path::PathBuf>::new());
    expect_no_instance_left(&profile, took, "Stdin");
}

/// Quitting with a followed file open, normally or by SIGTERM, removes the
/// Instance's folder with every document folder in it, including the one the
/// capture thread still owns when the editor shuts down. Several runs each,
/// since the capture thread used to lose the race against process exit about
/// half of the time.
#[test]
fn quitting_while_following_leaves_no_working_directory() {
    for (run, terminate) in (0..8).map(|run| (run, run % 2 == 1)) {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("app.log");
        std::fs::write(&path, b"followed line\n").unwrap();
        let mut process = PtyChild::editor_with_args(
            Some("xterm-256color"),
            [std::ffi::OsStr::new("--follow"), path.as_os_str()],
        );
        let temporary = process.temporary.as_ref().unwrap().path().to_owned();
        let profile = process._state_root.as_ref().unwrap().path().join("state");
        process.expect_body("followed line", support::timeout());
        process.expect_status("Waiting for more");
        assert!(
            !document_folders(&profile).is_empty(),
            "the follow capture should work in the profile"
        );
        let quit = if terminate {
            let quit = Instant::now();
            nix::sys::signal::kill(process.editor_pid(), Signal::SIGTERM).unwrap();
            assert_eq!(process.wait().code(), Some(143));
            quit
        } else {
            process.send(b"\x11");
            process.expect("discard retained stream history");
            let quit = Instant::now();
            process.send(b"\x1b[Z\r");
            assert!(process.wait().success());
            quit
        };
        let took = quit.elapsed();
        process.assert_restored();
        let what = format!("run {run} (SIGTERM: {terminate})");
        expect_no_instance_left(&profile, took, &what);
        assert_eq!(entries(&temporary), Vec::<std::path::PathBuf>::new());
    }
}

/// What ede was doing when it was killed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Killed {
    Idle,
    TwentyTabs,
    Loading,
    Saving,
    Replacing,
    Following,
}

/// ede killed by SIGKILL cannot clean up. Whatever it was doing, the next start
/// with the profile shows the Session's Tabs and soon removes what the dead
/// Instance left, except for unsaved edits that it had backed up. No file of the user
/// is damaged.
#[test]
fn a_killed_instance_is_cleared_by_the_next_start() {
    const LARGE: usize = 64 << 20;
    for killed in [
        Killed::Idle,
        Killed::TwentyTabs,
        Killed::Loading,
        Killed::Saving,
        Killed::Replacing,
        Killed::Following,
    ] {
        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("state");
        let files = root.path().join("files");
        std::fs::create_dir(&files).unwrap();
        let count = match killed {
            Killed::Idle => 0,
            Killed::TwentyTabs | Killed::Replacing => 20,
            _ => 1,
        };
        let paths: Vec<_> = (0..count)
            .map(|index| {
                let path = files.join(format!("file{index:02}.txt"));
                let text = if matches!(killed, Killed::Loading | Killed::Saving) {
                    let mut text = b"apple line\n".repeat(LARGE / 11 + 1);
                    text.truncate(LARGE);
                    text
                } else {
                    format!("apple {index}\n").into_bytes()
                };
                std::fs::write(&path, text).unwrap();
                path
            })
            .collect();
        let mut args: Vec<&std::ffi::OsStr> = Vec::new();
        if killed == Killed::Following {
            args.push("--follow".as_ref());
        }
        args.extend(paths.iter().map(|path| path.as_os_str()));
        let mut process = PtyChild::editor_with_state(Some("xterm-256color"), args, Some(&profile));
        match killed {
            Killed::Idle => process.expect_status("No open tabs"),
            Killed::Loading => {
                wait_until(&mut process, "the file never started to load", || {
                    document_folders(&profile)
                        .iter()
                        .any(|folder| folder.join("text").exists())
                });
            }
            Killed::Following => {
                process.expect_body("apple 0", support::timeout());
                process.expect_status("Waiting for more");
            }
            Killed::Saving => {
                process.expect_body("apple line", support::timeout());
                process.expect_status("Ready");
                process.send(b"!");
                process.expect_body("!apple line", support::timeout());
                process.send(b"\x13");
                // Save writes a new file beside the old one first.
                wait_until(&mut process, "Save never started", || {
                    entries(&files).len() > 1
                });
            }
            Killed::TwentyTabs => {
                process.expect_body("apple 0", support::timeout());
                process.expect_status("Ready");
                for index in 1..count {
                    process.send(b"\x1b[19~");
                    process.expect_body(&format!("apple {index}"), support::timeout());
                }
                // Tabs that sleep leave their files behind as well.
                wait_until(&mut process, "no Tab went to sleep", || {
                    let folders = document_folders(&profile);
                    let asleep = |folder: &&std::path::PathBuf| folder.join("view").exists();
                    folders.iter().filter(asleep).count() >= count - 12
                });
            }
            Killed::Replacing => {
                process.expect_body("apple 0", support::timeout());
                process.expect_status("Ready");
            }
        }
        if killed == Killed::Replacing {
            process.send(b"\x08apple\tpear");
            process.expect("pear");
            process.click_label("› Options", 1);
            process.click_label("[Current tab]", 1);
            process.expect("Current session<");
            process.click_label("[Find]", 1);
            process.expect("1 of 20 matches");
            process.click_label("[Replace All]", 1);
            process.expect("Replace all — confirm scope");
            process.send(b"\x1b[D\r");
            // Now ede has read the keys and replaces. On macOS the shell gets
            // keys that ede left unread, and an Enter among them would end it.
            process.expect_absent("confirm scope");
        }
        kill(process.editor_pid(), Signal::SIGKILL).unwrap();
        process.expect_raw("EDE_EXIT:137");
        // The shell waits for a line. ede may have been killed before it had
        // its settings, which sending a key waits for.
        process.keep_alive = false;
        process.reply(b"\n");
        assert_eq!(process.wait().code(), Some(137), "{killed:?}");
        let left = instance_folders(&profile);
        let [dead] = left.as_slice() else {
            panic!("{killed:?}: expected the dead Instance: {left:?}");
        };
        assert!(dead.join("work").exists(), "{killed:?}");
        let has_edits = dead.join("backup").exists();
        let may_have_edits = matches!(killed, Killed::Saving | Killed::Replacing);
        assert!(may_have_edits || !has_edits, "{killed:?}");

        let started = Instant::now();
        let mut next = PtyChild::editor_with_state(
            Some("xterm-256color"),
            std::iter::empty::<&str>(),
            Some(&profile),
        );
        if has_edits {
            next.expect_status("Restored your unsaved edits to file");
            wait_until(&mut next, "the backup stayed", || {
                !dead.join("backup").exists()
            });
        } else {
            next.expect_status("No open tabs");
            wait_until(&mut next, "the dead Instance's folder stayed", || {
                !dead.exists()
            });
        }
        let took = started.elapsed();
        assert!(
            took < Duration::from_secs(5),
            "{killed:?}: gone in {took:?}"
        );
        match killed {
            _ if has_edits => {
                next.choose_session("Session 1");
                next.expect("* file");
            }
            // The Tab of a followed file ends with its Instance.
            Killed::Idle | Killed::Following => {}
            Killed::TwentyTabs | Killed::Replacing => {
                next.choose_session("Session 1");
                next.expect_body("apple 0", support::timeout());
                next.expect("file00.txt");
                next.expect("file01.txt");
                // Shift+F8 or F7 goes back from the first Tab to the last.
                next.send(b"\x1b[18~");
                next.expect_body("apple 19", support::timeout());
            }
            Killed::Loading | Killed::Saving => {
                next.choose_session("Session 1");
                next.expect_body("apple line", support::timeout());
                next.expect("file00.txt");
                next.expect_status("Ready");
            }
        }
        for (index, path) in paths.iter().enumerate() {
            let text = std::fs::read(path).unwrap();
            let text = text.strip_prefix(b"!").unwrap_or(&text);
            if matches!(killed, Killed::Loading | Killed::Saving) {
                assert_eq!(text.len(), LARGE, "{killed:?}");
                assert!(text.starts_with(b"apple line\n"), "{killed:?}");
            } else {
                assert_eq!(text, format!("apple {index}\n").as_bytes(), "{killed:?}");
            }
        }
        if has_edits {
            assert!(dead.join("work").exists(), "{killed:?}");
            continue;
        }
        next.send(b"\x11");
        assert!(next.wait().success(), "{killed:?}");
        assert_eq!(
            instance_folders(&profile),
            Vec::<std::path::PathBuf>::new(),
            "{killed:?}"
        );
    }
}

/// A second Instance on the same profile, starting and quitting, leaves the
/// working files of the first alone: its Tabs still read, edit and save.
#[test]
fn a_second_instance_leaves_the_working_files_of_the_first() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("state");
    let paths = ["one.txt", "two.txt"].map(|name| root.path().join(name));
    for (path, text) in paths.iter().zip(["first text\n", "second text\n"]) {
        std::fs::write(path, text).unwrap();
    }
    let mut first = PtyChild::editor_with_state(Some("xterm-256color"), &paths, Some(&profile));
    first.expect_body("first text", support::timeout());
    first.expect_status("Ready");
    first.send(b"\x1b[19~");
    first.expect_body("second text", support::timeout());
    first.expect_status("Ready");
    first.send(b"\x1b[18~");
    first.expect_body("first text", support::timeout());
    assert_eq!(document_folders(&profile).len(), 2);
    let [instance] = instance_folders(&profile).try_into().unwrap();
    let files = |folder: &std::path::Path| {
        let mut names: Vec<_> = entries(folder)
            .iter()
            .flat_map(|path| entries(path).into_iter().chain([path.clone()]))
            .collect();
        names.sort();
        names
    };
    let before = files(&instance.join("work"));
    assert!(before.len() > 2, "{before:?}");

    let mut second = PtyChild::editor_with_state(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        Some(&profile),
    );
    second.expect_status("No open tabs");
    assert_eq!(instance_folders(&profile).len(), 2);
    assert_eq!(files(&instance.join("work")), before);
    first.send(b"!");
    first.expect_body("!first text", support::timeout());
    first.send(b"\x1b[19~");
    first.expect_body("second text", support::timeout());
    second.send(b"\x11");
    assert!(second.wait().success());
    assert_eq!(instance_folders(&profile), std::slice::from_ref(&instance));
    assert_eq!(files(&instance.join("work")), before);
    first.send(b"\x1b[18~");
    first.expect_body("!first text", support::timeout());
    first.send(b"\x13");
    first.expect_status("Saved");
    assert_eq!(std::fs::read(&paths[0]).unwrap(), b"!first text\n");
    first.send(b"\x11");
    assert!(first.wait().success());
    assert_eq!(instance_folders(&profile), Vec::<std::path::PathBuf>::new());
}

/// The catalog has the form that ede 0.4 refuses while any ede runs, and after
/// a crash. The last one that quits leaves it as ede 0.4 reads it. What one
/// does the other shows, however each of them ends.
#[test]
fn two_instances_share_the_catalog_and_the_last_puts_it_to_rest() {
    use nix::sys::signal::{Signal, kill};
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("state");
    let magic = || std::fs::read(profile.join("catalog")).unwrap()[..8].to_vec();
    let mut first = recovery_editor(&profile);
    first.expect_status("No open tabs");
    assert_eq!(magic(), b"EDECAT03");
    let mut second = recovery_editor(&profile);
    second.expect_status("No open tabs");
    first.new_scratch();
    second.expect("Untitled 1");
    // Ctrl+N: a new scratch.
    second.send(b"\x0e");
    second.expect_active_tab("Untitled 2");
    first.expect("Untitled 2");
    first.send(b"\x11");
    assert!(first.wait().success());
    assert_eq!(magic(), b"EDECAT03", "the second one runs");

    kill(second.editor_pid(), Signal::SIGKILL).unwrap();
    assert_eq!(second.wait().code(), Some(128 + 9));
    assert_eq!(magic(), b"EDECAT03", "nobody could put it to rest");
    let mut third = recovery_editor(&profile);
    third.expect("Untitled 1");
    third.expect("Untitled 2");
    third.expect_ready();
    third.send(b"\x11");
    assert!(third.wait().success());
    assert_eq!(magic(), b"EDECAT02");
    assert_eq!(instance_folders(&profile), Vec::<std::path::PathBuf>::new());
}

/// With a limit on the size of files (`ulimit -f`) a working file can not grow past it.
/// The system ends a program that writes more, unless it asks for an error. So ede goes
/// on, says why it did not take the letter, and what was typed before can be saved.
#[test]
fn a_limit_on_the_size_of_files_does_not_end_ede() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("a.txt");
    std::fs::write(&path, "text\n").unwrap();
    let profile = root.path().join("state");
    // 64 KiB, or twice that where the shell counts in KiB.
    let limited = "ulimit -f 128 && exec \"$0\" \"$@\"";
    let mut process = PtyChild::other_editor(
        "/bin/sh".as_ref(),
        Some("xterm-256color"),
        [
            "-c".as_ref(),
            limited.as_ref(),
            env!("CARGO_BIN_EXE_ede").as_ref(),
            path.as_os_str(),
        ],
        Some(&profile),
        None,
        None,
    );
    process.expect_body("text", support::timeout());
    process.expect_status("Ready");
    let mut typed = 0;
    while !process.parser.screen().contents().contains("Dismiss") {
        assert!(typed < 5_000, "{}", process.parser.screen().contents());
        process.send(b"x");
        typed += 1;
        process.barrier();
    }
    process.expect("File too large");
    process.send(b"\r");
    process.expect_absent("Dismiss");
    process.send(b"\x13");
    process.expect_status("Saved");
    let saved = std::fs::read_to_string(&path).unwrap();
    assert_eq!(saved, format!("{}text\n", "x".repeat(typed - 1)));
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// ede works on a disk with little room, where the files of the user are, too. When next to
/// nothing is left, it takes no more letters, and what was typed can still be saved and
/// stored. With less than 1 MiB only what needs more fails, with the reason: open Tabs
/// can still be read, nothing in them is lost, and ede can be ended and shows the
/// scratch's last checkpoint when it starts again.
///
/// `EDE_TEST_SMALL_DISK` is an empty folder on a file system with between 60 and
/// 400 MiB of free space. On Linux: `mount -t tmpfs -o size=100m tmpfs FOLDER`.
#[test]
#[ignore = "needs a small file system: set EDE_TEST_SMALL_DISK"]
fn a_full_disk_fails_only_what_needs_space() {
    const MIB: u64 = 1 << 20;
    let disk = std::env::var_os("EDE_TEST_SMALL_DISK").expect("set EDE_TEST_SMALL_DISK");
    let root = tempfile::tempdir_in(disk).unwrap();
    let free = || {
        let stat = nix::sys::statvfs::statvfs(root.path()).unwrap();
        stat.blocks_available() as u64 * stat.fragment_size() as u64
    };
    assert!((60 * MIB..400 * MIB).contains(&free()), "{} bytes", free());
    let filler = root.path().join("filler");
    let fill = |left: u64| {
        let mut file = File::options()
            .create(true)
            .append(true)
            .open(&filler)
            .unwrap();
        while free() > left {
            let bytes = (free() - left).min(MIB) as usize;
            if file.write_all(&vec![1; bytes]).is_err() {
                break;
            }
        }
    };
    let profile = root.path().join("state");
    let one = root.path().join("one.txt");
    let two = root.path().join("two.txt");
    std::fs::write(&one, "first text\n").unwrap();
    std::fs::write(&two, "second text\n").unwrap();
    let open = |process: &mut PtyChild, path: &std::path::Path| {
        process.send(b"\x0f");
        process.expect("Open file");
        process.send(b"\t\x01");
        process.send(path.as_os_str().as_encoded_bytes());
        process.send(b"\r");
    };
    let refused = |process: &mut PtyChild, reason: &str| {
        process.expect(reason);
        process.expect("Dismiss");
        process.send(b"\r");
        process.expect_absent("Dismiss");
    };
    let start = |names: &[&std::path::Path]| {
        PtyChild::editor_with_state(Some("xterm-256color"), names, Some(&profile))
    };

    // Little room.
    let mut process = start(&[&one]);
    process.expect_body("first text", support::timeout());
    process.expect_status("Ready");
    process.send(b"\x0e");
    process.expect("Untitled");
    process.expect_status("Ready");
    process.send(b"checkpointed");
    process.expect_body("checkpointed", support::timeout());
    wait_until(&mut process, "the scratch was never checkpointed", || {
        entries(&profile.join("objects"))
            .iter()
            .any(|object| std::fs::read(object).is_ok_and(|text| text == b"checkpointed"))
    });
    open(&mut process, &two);
    process.expect_body("second text", support::timeout());
    process.send(b"my \x1b[200~own \x1b[201~");
    process.expect_body("my own second text", support::timeout());
    process.send(b"\x13");
    process.expect_status("Saved");
    assert_eq!(std::fs::read(&two).unwrap(), b"my own second text\n");
    process.send(b"\x11");
    assert!(process.wait().success());

    // Next to no room.
    let mut process = start(&[]);
    process.choose_session("Session 1");
    process.expect_body("my own second text", support::timeout());
    process.click_label("one.txt", 1);
    process.expect_body("first text", support::timeout());
    process.send(b"my ");
    process.expect_body("my first text", support::timeout());
    fill(4 * MIB);
    process.send(b"!");
    refused(&mut process, "insufficient working disk space");
    process.expect_body("my first text", support::timeout());
    process.send(b"\x13");
    process.expect_status("Saved");
    assert_eq!(std::fs::read(&one).unwrap(), b"my first text\n");
    process.send(b"\x11");
    assert!(process.wait().success());

    // Less than the saved list needs.
    std::fs::remove_file(&filler).unwrap();
    let mut process = start(&[]);
    process.choose_session("Session 1");
    process.expect_body("my first text", support::timeout());
    process.click_label("Untitled", 1);
    process.expect_body("checkpointed", support::timeout());
    fill(MIB / 2);
    let three = root.path().join("three.txt");
    std::fs::File::create(&three).unwrap();
    // ede says so when it lists the new Tab in the catalog, the first thing
    // here that needs space. Later steps need some for a working file.
    open(&mut process, &three);
    refused(&mut process, "Insufficient recovery disk space");
    process.click_label("one.txt", 1);
    process.expect_status("2 lines · 14 B");
    process.barrier();
    if process.parser.screen().contents().contains("Dismiss") {
        // Showing the Tab again compared it with its file.
        refused(&mut process, "insufficient working disk space");
    }
    process.expect_body("my first text", support::timeout());
    process.send(b"!");
    refused(&mut process, "insufficient working disk space");
    process.expect_body("my first text", support::timeout());
    // Quit first saves where the carets are, and says why it cannot.
    process.send(b"\x11");
    refused(&mut process, "Insufficient recovery disk space");

    std::fs::remove_file(&filler).unwrap();
    process.send(b"!");
    process.expect_body("my !first text", support::timeout());
    process.send(b"\x13");
    process.expect_status("Saved");
    fill(MIB / 2);
    process.send(b"\x11");
    refused(&mut process, "Insufficient recovery disk space");
    process.expect_body("my !first text", support::timeout());
    kill(process.editor_pid(), Signal::SIGTERM).unwrap();
    assert_eq!(process.wait().code(), Some(143));
    process.assert_restored();
    assert_eq!(instance_folders(&profile), Vec::<std::path::PathBuf>::new());
    std::fs::remove_file(&filler).unwrap();
    let mut next = start(&[]);
    next.choose_session("Session 1");
    next.expect_body("my !first text", support::timeout());
    next.expect_status("Ready");
    next.click_label("Untitled", 1);
    next.expect_body("checkpointed", support::timeout());
    next.send(b"\x11");
    assert!(next.wait().success());
}

/// Removing the working files of an Instance holds nobody up, however large
/// they are: `EDE_BENCH_MIB` (2,048) in 2,000 files, first left by an Instance
/// that was killed and then by one that quits. Meanwhile a start shows its
/// text and another Instance opens Tabs, which changes the shared catalog.
#[test]
#[ignore = "writes 4 GiB; run in release mode"]
fn removing_large_working_files_holds_nobody_up() {
    let size = std::env::var("EDE_BENCH_MIB").map_or(2048, |value| value.parse().unwrap());
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("state");
    let path = root.path().join("file.txt");
    std::fs::write(&path, "hello\n").unwrap();
    let block = vec![b'x'; (size << 20) / 2000];
    let plant = |instance: &std::path::Path| {
        for number in 0..2000 {
            let name = format!("planted-{number}");
            std::fs::write(instance.join("work").join(name), &block).unwrap();
        }
        // Data that is not on the disk yet is removed for free.
        nix::unistd::sync();
    };
    let start = |profile: &std::path::Path| {
        let started = Instant::now();
        let mut process = PtyChild::editor_with_state(
            Some("xterm-256color"),
            std::slice::from_ref(&path),
            Some(profile),
        );
        process.expect_body("hello", support::timeout());
        (process, started.elapsed())
    };
    // Open Tabs while `busy` holds, and return the slowest one. Each is given
    // some text, so that the size on screen shows when the next one is there.
    let open_tabs = |process: &mut PtyChild, busy: &dyn Fn() -> bool| {
        let (mut slowest, mut count) = (Duration::ZERO, 0);
        while busy() || count < 5 {
            count += 1;
            let started = Instant::now();
            process.send(b"\x0e");
            process.expect_status("1 line · 0 B");
            slowest = slowest.max(started.elapsed());
            process.send(b"hello");
            process.expect_body("hello", support::timeout());
        }
        (slowest, count)
    };

    let (mut process, empty) = start(&root.path().join("other"));
    let (usual, _) = open_tabs(&mut process, &|| false);
    process.send(b"\x11");
    assert!(process.wait().success());

    // Left by a killed Instance.
    let (mut killed, _) = start(&profile);
    let [dead] = instance_folders(&profile).try_into().unwrap();
    plant(&dead);
    kill(killed.editor_pid(), Signal::SIGKILL).unwrap();
    assert_eq!(killed.wait().code(), Some(137));
    let (mut process, full) = start(&profile);
    let left = dead.exists();
    let (during_sweep, tabs) = open_tabs(&mut process, &|| dead.exists());
    eprintln!(
        "large_work first_text_ms empty={:.0} full={:.0} still_there={left}",
        empty.as_secs_f64() * 1e3,
        full.as_secs_f64() * 1e3
    );
    eprintln!(
        "large_work tab_ms usual={:.0} during_sweep={:.0} tabs={tabs}",
        usual.as_secs_f64() * 1e3,
        during_sweep.as_secs_f64() * 1e3
    );

    // Left by an Instance that quits.
    let before = instance_folders(&profile);
    let (mut quits, _) = start(&profile);
    let quitting = instance_folders(&profile)
        .into_iter()
        .find(|instance| !before.contains(instance))
        .unwrap();
    plant(&quitting);
    let started = Instant::now();
    quits.send(b"\x11");
    let (during_quit, tabs) = open_tabs(&mut process, &|| quitting.exists());
    eprintln!(
        "large_work tab_ms during_quit={:.0} tabs={tabs} quit_ms={:.0}",
        during_quit.as_secs_f64() * 1e3,
        started.elapsed().as_secs_f64() * 1e3
    );
    assert!(quits.wait().success());
    let limit = usual + Duration::from_millis(100);
    assert!(during_sweep < limit && during_quit < limit);
    assert!(full < empty + Duration::from_millis(100));
}

/// How long the steps take that go through working files: opening a file of
/// `EDE_BENCH_MIB` (200) until it can be edited, typing in it, saving it, and
/// pasting `EDE_PASTE_MIB` (64) into a new scratch. `EDE_BENCH_EDITOR` names
/// another build of ede to compare with. The files and the profile go in the
/// folder `EDE_BENCH_PROFILE`, else in the system's temporary folder.
#[test]
#[ignore = "speed of the working files; run in release mode"]
fn working_files_benchmark() {
    let mib = |name: &str, default: usize| {
        std::env::var(name).map_or(default, |value| value.parse().unwrap())
    };
    let (size, paste) = (mib("EDE_BENCH_MIB", 200), mib("EDE_PASTE_MIB", 64));
    let binary = std::env::var_os("EDE_BENCH_EDITOR");
    let binary = binary.unwrap_or_else(|| env!("CARGO_BIN_EXE_ede").into());
    let root = match std::env::var_os("EDE_BENCH_PROFILE") {
        Some(parent) => tempfile::tempdir_in(parent).unwrap(),
        None => tempfile::tempdir().unwrap(),
    };
    let path = root.path().join("large.txt");
    let mut block = b"0123456789abcdef0123456789abcdef0123456789abcde\n".repeat((1 << 20) / 48 + 1);
    block.truncate(1 << 20);
    let mut file = File::create(&path).unwrap();
    for _ in 0..size {
        file.write_all(&block).unwrap();
    }
    file.sync_all().unwrap();
    let mut results: [Vec<f64>; 5] = Default::default();
    // Each run types a letter of its own, because the file keeps the others.
    for (run, letter) in ["V", "W", "X", "Y", "Z"].into_iter().enumerate() {
        let profile = root.path().join(format!("state{run}"));
        let millis = |started: Instant| started.elapsed().as_secs_f64() * 1000.0;
        let started = Instant::now();
        let mut process = PtyChild::other_editor(
            &binary,
            Some("xterm-256color"),
            [&path],
            Some(&profile),
            None,
            None,
        );
        process.expect_with_timeout("Ready", Duration::from_secs(120));
        results[0].push(millis(started));
        let mut typed = Vec::new();
        for count in 1..=20 {
            let started = Instant::now();
            process.send(letter.as_bytes());
            process.expect_body(&letter.repeat(count), support::timeout());
            typed.push(millis(started));
        }
        typed.sort_by(f64::total_cmp);
        results[1].push(typed[10]);
        let started = Instant::now();
        process.send(b"\x13");
        process.expect_with_timeout("Saved", Duration::from_secs(120));
        results[2].push(millis(started));
        process.send(b"\x0e");
        process.expect("Untitled");
        process.expect_status("Ready");
        let started = Instant::now();
        process.send(b"\x1b[200~");
        for _ in 0..paste * 16 {
            process.send(&[b'p'; 64 << 10]);
        }
        process.send(b"PASTE_END\x1b[201~");
        process.expect_body("PASTE_END", Duration::from_secs(120));
        results[3].push(millis(started));
        let started = Instant::now();
        kill(process.editor_pid(), Signal::SIGTERM).unwrap();
        assert_eq!(process.wait().code(), Some(143));
        results[4].push(millis(started));
    }
    for (step, times) in ["open", "type", "save", "paste", "quit"]
        .into_iter()
        .zip(&mut results)
    {
        times.sort_by(f64::total_cmp);
        eprintln!(
            "working_files step={step} size_MiB={size} paste_MiB={paste} median_ms={:.2} min_ms={:.2} max_ms={:.2}",
            times[2], times[0], times[4]
        );
    }
}

// ---- Line numbers and Go To (0.3.1) ----

/// Write `count` lines reading `line N` to a new file in `directory`.
fn numbered_file(directory: &std::path::Path, count: usize) -> std::path::PathBuf {
    let path = directory.join("lines.txt");
    let text: String = (1..=count).map(|n| format!("line {n}\n")).collect();
    std::fs::write(&path, text).unwrap();
    path
}

/// Document rows of the current screen: everything between the upper rule
/// and the lower rule.
fn document_rows(process: &mut PtyChild) -> Vec<String> {
    process.drain();
    let screen = process.parser.screen();
    let height = usize::from(screen.size().0.get());
    screen
        .rows(0, ALL_COLUMNS)
        .skip(2)
        .take(height.saturating_sub(4))
        .map(|row| row.trim_end().to_owned())
        .collect()
}

/// A10: Go To scrolls an off-screen target into view. In 0.3.0 the caret
/// moved but the view stayed at the top.
#[test]
fn go_to_reveals_an_off_screen_line() {
    let directory = tempfile::tempdir().unwrap();
    let path = numbered_file(directory.path(), 201);
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect_status("Ready");
    process.send(b"\x07");
    process.expect("Go to");
    process.send(b"150\r");
    process.expect_status("Ln 150, Col 1");
    process.expect_body("line 150", support::timeout());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A1/A2: with no config file the gutter shows right-aligned numbers in
/// `max(3, digits) + 1` cells and widens when the document reaches line
/// 1,000; rows past the end have no number.
#[test]
fn line_numbers_show_by_default_and_widen_at_line_1000() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("lines.txt");
    let text: Vec<String> = (1..=999).map(|n| format!("line {n}")).collect();
    std::fs::write(&path, text.join("\n")).unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect_status("Ready");
    process.expect_top_row("  1 line 1");
    // Go to the last line and add line 1,000.
    process.send(b"\x07999\r");
    process.expect_status("Ln 999");
    process.expect_body("999 line 999", support::timeout());
    process.send(b"\x1b[F\r");
    process.expect_status("Ln 1000, Col 1");
    process.expect_body(" 999 line 999", support::timeout());
    process.expect_body("1000 ", support::timeout());
    // A short document leaves rows past its end blank.
    process.send(b"\x11");
    process.expect_quit_confirmation("lines.txt");
    process.send(b"\x1b[Z\x1b[Z\r");
    process.wait();
    let short = directory.path().join("short.txt");
    std::fs::write(&short, "a\nb").unwrap();
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&short));
    process.expect_status("Ready");
    process.expect_top_row("  1 a");
    let rows = document_rows(&mut process);
    assert_eq!(rows[1], "  2 b");
    assert!(rows[2].trim().is_empty(), "{rows:?}");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A7: a click on a line number selects the line; a drag from a number
/// selects whole lines; Shift-click extends to whole lines. Deleting the
/// selection shows exactly what was selected.
#[test]
fn gutter_clicks_and_drags_select_whole_lines() {
    let directory = tempfile::tempdir().unwrap();
    let path = numbered_file(directory.path(), 8);
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect_status("Ready");
    process.expect_top_row("  1 line 1");
    // Rows are 1-based terminal rows: document line N is on row N + 2.
    let click = |process: &mut PtyChild, button: u8, column: u16, row: u16| {
        process.send(
            format!("\x1b[<{button};{column};{row}M\x1b[<{button};{column};{row}m").as_bytes(),
        );
    };
    // Click the number of line 3: the caret ends the selected line.
    click(&mut process, 0, 2, 5);
    process.expect_status("Ln 3, Col 7");
    // Shift-click line 5 extends to its end; Backspace removes lines 3–5's text.
    click(&mut process, 4, 3, 7);
    process.expect_status("Ln 5, Col 7");
    process.send(b"\x7f");
    process.expect_status("Ln 3, Col 1");
    let rows = document_rows(&mut process);
    assert_eq!(
        &rows[..4],
        ["  1 line 1", "  2 line 2", "  3", "  4 line 6"],
        "{rows:?}"
    );
    // Drag upwards from line 6 (now line 4) to line 2: from line 2's start to line 4's end.
    process.send(b"\x1b[<0;2;6M\x1b[<32;2;5M\x1b[<32;2;4M\x1b[<0;2;4m");
    process.expect_status("Ln 2, Col 1");
    process.send(b"x");
    process.expect_status("Ln 2, Col 2");
    let rows = document_rows(&mut process);
    assert_eq!(
        &rows[..3],
        ["  1 line 1", "  2 x", "  3 line 7"],
        "{rows:?}"
    );
    process.send(b"\x11");
    process.expect_quit_confirmation("lines.txt");
    process.send(b"\x1b[Z\x1b[Z\r");
    process.wait();
}

/// A8/A9/A13: the compact Go To prompt shows the range, refuses lines out
/// of range in place, and moves by signed lines and cells.
#[test]
fn go_to_prompt_checks_ranges_and_moves_relatively() {
    let directory = tempfile::tempdir().unwrap();
    let path = numbered_file(directory.path(), 40);
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect_status("Ready");
    process.send(b"\x07");
    process.expect("Go to [±]line[:[±]cell] · 1–41");
    process.expect("[Go]");
    process.send(b"42\r");
    process.expect("Last line is 41");
    process.send(b"\x7f\x7f20:3\r");
    process.expect_absent("Go to [±]line");
    process.expect_status("Ln 20, Col 3");
    process.send(b"\x07+5\r");
    process.expect_status("Ln 25, Col 3");
    process.send(b"\x07-30\r");
    process.expect("Only 24 lines above");
    process.send(b"\x7f\x7f\x7f-4:+2\r");
    process.expect_status("Ln 21, Col 5");
    process.send(b"\x07:-99\r");
    process.expect_status("Ln 21, Col 1");
    process.send(b"\x07x\r");
    process.expect("Use LINE[:CELL]; ± for relative");
    process.send(b"\x1b");
    process.expect_absent("Go to [±]line");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A6: Toggle line numbers hides the gutter at once and saves
/// `line_numbers = false`; turning them back on removes the key. With
/// `--safe-config` the change stays in the window.
#[test]
fn toggle_line_numbers_saves_or_stays_in_the_window() {
    let directory = tempfile::tempdir().unwrap();
    let path = numbered_file(directory.path(), 5);
    let config = tempfile::tempdir().unwrap();
    std::fs::create_dir(config.path().join("ede")).unwrap();
    let file = config.path().join("ede/config.toml");
    std::fs::write(&file, "# kept\n[editor]\nfind_match_rows = 4\n").unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [path.as_os_str()],
        None,
        Some(config.path()),
        None,
    );
    process.expect_status("Ready");
    process.expect_top_row("  1 line 1");
    run_action(&mut process, "Settings", 2);
    process.expect_status("Line numbers off (saved)");
    process.expect_top_row("line 1");
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(saved.contains("line_numbers = false"), "{saved}");
    assert!(saved.contains("# kept") && saved.contains("find_match_rows = 4"));
    run_action(&mut process, "Settings", 2);
    process.expect_status("Line numbers on (saved)");
    process.expect_top_row("  1 line 1");
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(!saved.contains("line_numbers"), "{saved}");
    process.send(b"\x11");
    assert!(process.wait().success());

    let mut process = PtyChild::editor_with_args(
        Some("xterm-256color"),
        [std::ffi::OsStr::new("--safe-config"), path.as_os_str()],
    );
    process.expect_status("Ready");
    process.expect_top_row("  1 line 1");
    run_action(&mut process, "Settings", 2);
    process.expect_status("Line numbers off · not saved (read-only)");
    process.expect_top_row("line 1");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A4/A12: a Follow tab numbers its retained lines and keeps numbering
/// after a truncation seam; Relative numbering counts from the caret.
#[test]
fn follow_tabs_number_retained_lines_across_a_seam() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("app.log");
    std::fs::write(&path, "first\nsecond\n").unwrap();
    let config = tempfile::tempdir().unwrap();
    std::fs::create_dir(config.path().join("ede")).unwrap();
    std::fs::write(
        config.path().join("ede/config.toml"),
        "[editor]\nline_number_style = \"relative\"\n",
    )
    .unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [std::ffi::OsStr::new("--follow"), path.as_os_str()],
        None,
        Some(config.path()),
        None,
    );
    process.expect_body("second", support::timeout());
    process.expect_status("Waiting for more");
    // Truncate and rewrite: the new generation continues the count.
    std::fs::write(&path, "third\n").unwrap();
    process.expect_body("third", support::timeout());
    // Relative numbering: Ctrl+Home puts the caret on line 1 (bold, left
    // aligned); the other rows show their distance.
    process.send(b"\x1b[1;5H");
    process.expect_status("Ln 1, Col 1");
    process.expect_top_row("1   first");
    let rows = document_rows(&mut process);
    assert_eq!(&rows[1..3], ["  1 second", "  2 third"], "{rows:?}");
    process.send(b"\x11");
    process.expect("discard retained stream history");
    process.send(b"\x1b[Z\r");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A9/A10: with Find expanded, Go To opens over Find's corner and reveals
/// its target above the Find window, about 80% down the rows left visible.
#[test]
fn go_to_with_find_open_reveals_above_the_find_window() {
    let directory = tempfile::tempdir().unwrap();
    let path = numbered_file(directory.path(), 201);
    let mut process = PtyChild::editor_with_path(Some("xterm-256color"), Some(&path));
    process.expect_status("Ready");
    process.send(b"\x06");
    process.expect("Match Whole Word off");
    process.send(b"\x07");
    process.expect("Go to [±]line[:[±]cell] · 1–202");
    process.send(b"150\r");
    process.expect_absent("Go to [±]line");
    process.expect_status("Ln 150, Col 1");
    process.expect("Match Whole Word off");
    let deadline = support::deadline();
    loop {
        let rows = document_rows(&mut process);
        // Find covers the bottom rows: 13 stay visible, so m = 2 and the
        // target is on row 10.
        if rows[10].starts_with("150 line 150") {
            break;
        }
        assert!(Instant::now() < deadline, "{rows:?}");
        thread::sleep(Duration::from_millis(5));
    }
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// A1/A4: a stdin tab numbers the lines it has retained as they arrive.
#[test]
fn stdin_tabs_number_retained_lines() {
    let (mut process, mut writer) = piped_editor();
    writer.write_all(b"alpha\nbeta\n").unwrap();
    process.expect_body("  2 beta", support::timeout());
    writer.write_all(b"gamma\n").unwrap();
    process.expect_body("  3 gamma", support::timeout());
    let rows = document_rows(&mut process);
    assert!(rows.iter().any(|row| row == "  1 alpha"), "{rows:?}");
    drop(writer);
    process.expect("Editable scratch");
    process.send(b"\x11");
    process.wait();
}

/// Save the edit just typed and wait for it to be acknowledged.
///
/// The tab strip marks a modified tab with `*`. Waiting for the mark before
/// saving shows the edit was applied; after the save, the mark going away
/// shows the editor acknowledged it, so a following Quit asks nothing.
fn expect_saved(process: &mut PtyChild, path: &std::path::Path, expected: &str) {
    let modified = |process: &mut PtyChild| {
        process.drain();
        let strip = process.parser.screen().rows(0, ALL_COLUMNS).next().unwrap();
        strip.contains('*')
    };
    let deadline = support::deadline();
    while !modified(process) {
        assert!(
            Instant::now() < deadline,
            "the edit never showed as modified\n{}",
            process.parser.screen().contents()
        );
        thread::sleep(Duration::from_millis(5));
    }
    process.send(b"\x13");
    loop {
        if !modified(process) && std::fs::read_to_string(path).is_ok_and(|text| text == expected) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "file holds {:?}, not {expected:?}\n{}",
            std::fs::read_to_string(path),
            process.parser.screen().contents()
        );
        thread::sleep(Duration::from_millis(5));
    }
}

/// A1, A5, A7, A8: Ctrl+click adds carets that type, copy and undo
/// together; the status row counts them; a press reported twice adds one
/// caret; Ctrl+click on a caret removes it; Escape returns to one caret.
#[test]
fn ctrl_click_adds_carets_that_edit_together() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("multi.txt");
    std::fs::write(&path, "one\ntwo\nthree\nfour\n").unwrap();
    let mut process = mouse_copy_editor(&directory, &[&path]);
    process.expect_status("Ln 1, Col 1");
    // Button 16 is the left button with Ctrl held.
    let (row, column) = process.label_position("two");
    mouse_clicks(&mut process, column, row, 16, 1);
    process.expect_status("Ln 2, Col 1 · 2 carets");
    mouse_clicks(&mut process, column, row + 1, 16, 1);
    process.expect_status("Ln 3, Col 1 · 3 carets");
    // The other carets are drawn in reverse video; the last keeps the cursor.
    process.drain();
    let cell = |process: &PtyChild, row: usize, column: usize| {
        process
            .parser
            .screen()
            .cell(row as u16 - 1, column as u16 - 1)
            .unwrap()
            .clone()
    };
    assert!(cell(&process, row - 1, column).inverse(), "the first caret");
    assert!(cell(&process, row, column).inverse(), "the second caret");
    assert!(!cell(&process, row + 1, column).inverse(), "the primary");
    process.send(b"X");
    process.expect("Xthree");
    process.expect("Xone");
    process.expect("Xtwo");
    process.expect_status("Ln 3, Col 2 · 3 carets");
    // One Undo removes all three, and Redo brings them back.
    process.send(b"\x1a");
    process.expect_status("Ln 3, Col 1 · 3 carets");
    process.expect_absent("Xone");
    process.send(b"\x19");
    process.expect("Xone");
    // Shift+End selects to each line's end; Copy joins the selections.
    process.send(b"\x1b[1;2F");
    expect_mouse_copy(&mut process, "one\ntwo\nthree");
    // macOS Terminal reports one press twice before its release.
    let (row, column) = process.label_position("four");
    let press = format!("\x1b[<16;{column};{row}M");
    process.send(format!("{press}{press}\x1b[<16;{column};{row}m").as_bytes());
    process.expect_status("Ln 4, Col 1 · 4 carets");
    // Ctrl+click on that caret removes it again.
    mouse_clicks(&mut process, column, row, 16, 1);
    process.expect_status("· 3 carets");
    // Typing replaces the three selections; Enter splits all three lines.
    process.send(b"Y\r");
    expect_saved(&mut process, &path, "XY\n\nXY\n\nXY\n\nfour\n");
    process.expect_status("· 3 carets");
    // Escape returns to one caret, where typing lands once.
    process.send(b"\x1b");
    process.expect_absent("3 carets");
    process.send(b"!");
    expect_saved(&mut process, &path, "XY\n\nXY\n\nXY\n!\nfour\n");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// B1–B5, B7: Ctrl+D selects the word and then each next occurrence,
/// reporting the wrap and the end; Ctrl+E skips; Ctrl+L selects all; the
/// selections are typed over together. Menu → Edit lists the commands.
#[test]
fn ctrl_d_selects_occurrences_that_are_replaced_together() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("words.txt");
    std::fs::write(&path, "cat dog cat\ncatalog cat\n").unwrap();
    let mut process = mouse_copy_editor(&directory, &[&path]);
    process.expect_status("Ln 1, Col 1");
    // The word, then the next whole-word occurrences; `catalog` is passed.
    process.send(b"\x04");
    process.expect_status("Ln 1, Col 4");
    process.send(b"\x04");
    process.expect_status("Ln 1, Col 12 · 2 carets");
    process.send(b"\x04");
    process.expect_status("Ln 2, Col 12 · 3 carets");
    process.send(b"\x04");
    process.expect_status("No more occurrences");
    expect_mouse_copy(&mut process, "cat\ncat\ncat");
    process.send(b"emu");
    expect_saved(&mut process, &path, "emu dog emu\ncatalog emu\n");
    // Undo restores the three selections; Escape leaves the last one.
    process.send(b"\x1a\x1a\x1a");
    process.expect("cat dog cat");
    // The save's status message is long, so the row shows the plain
    // position; the copy proves all three selections are back.
    expect_mouse_copy(&mut process, "cat\ncat\ncat");
    process.send(b"\x1b\x1b");
    process.expect_absent("carets");
    // From the last `cat`: Ctrl+D wraps to the first, and Ctrl+E skips it
    // for the one after.
    process.send(b"\x04");
    process.expect_status("Ln 2, Col 12");
    process.send(b"\x04");
    process.expect_status("Wrapped to the top");
    process.expect_status("Ln 1, Col 4 · 2 carets");
    process.send(b"\x05");
    process.expect_status("Ln 1, Col 12 · 2 carets");
    process.send(b"X");
    expect_saved(&mut process, &path, "cat dog X\ncatalog X\n");
    // Ctrl+L from a bare caret at the end of `X` selects every `X`.
    process.send(b"\x1b");
    process.expect_absent("carets");
    process.send(b"\x1b[1;5H\x1b[F");
    process.expect_status("Ln 1, Col 10");
    process.send(b"\x0c");
    process.expect_status("2 occurrences selected");
    process.send(b"Z");
    expect_saved(&mut process, &path, "cat dog Z\ncatalog Z\n");
    // The commands are in Menu → Edit with their shortcuts.
    process.send(b"\x1b");
    process.expect_absent("carets");
    process.send(b"\x1bOQ");
    process.click_label("Edit", 1);
    process.expect("Select next occurrence");
    process.expect("Skip occurrence");
    process.expect("Select all occurrences");
    process.send(b"\x1b");
    process.expect_absent("Skip occurrence");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// C1–C3: with one word selected its other whole-word occurrences are
/// underlined and the next one is bold; a space gets none; the setting
/// turns them off.
#[test]
fn a_selected_word_underlines_its_other_occurrences() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("hints.txt");
    std::fs::write(&path, "Tab AllTab Tab\nTab\n").unwrap();
    let mut process = mouse_copy_editor(&directory, &[&path]);
    process.expect_status("Ln 1, Col 1");
    let (row, column) = process.label_position("Tab AllTab");
    // (underlined, bold) for the cells of the four `Tab`s, in order.
    let marks = |process: &mut PtyChild| {
        process.drain();
        [
            (row, column),
            (row, column + 7),
            (row, column + 11),
            (row + 1, column),
        ]
        .map(|(row, column)| {
            let cell = process
                .parser
                .screen()
                .cell(row as u16 - 1, column as u16 - 1)
                .unwrap();
            (cell.underline(), cell.bold())
        })
    };
    let wait_for = |process: &mut PtyChild, expected: [(bool, bool); 4]| {
        let deadline = support::deadline();
        loop {
            let got = marks(process);
            if got == expected {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "marks {got:?}, not {expected:?}\n{}",
                process.parser.screen().contents()
            );
            thread::sleep(Duration::from_millis(5));
        }
    };
    let (none, plain, next) = ((false, false), (true, false), (true, true));
    wait_for(&mut process, [none; 4]);
    // Ctrl+D selects the word: the whole-word occurrences are underlined,
    // the next one in bold, and the `Tab` inside `AllTab` is left alone.
    process.send(b"\x04");
    process.expect_status("Ln 1, Col 4");
    wait_for(&mut process, [none, none, next, plain]);
    process.send(b"\x04");
    process.expect_status("· 2 carets");
    wait_for(&mut process, [none, none, none, next]);
    // A selected space has no underlines, and Ctrl+D still takes the next.
    process.send(b"\x1b\x1b\x1b[1;5H\x1b[C\x1b[C\x1b[C\x1b[1;2C");
    process.expect_status("Ln 1, Col 5");
    wait_for(&mut process, [none; 4]);
    process.send(b"\x04");
    process.expect_status("Ln 1, Col 12 · 2 carets");
    // Off in the configuration: no underlines.
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
    std::fs::write(
        directory.path().join("ede").join("config.toml"),
        "[clipboard]\ncopy_to_system = true\n[editor]\noccurrence_hints = false\n",
    )
    .unwrap();
    let mut process = PtyChild::editor_with_options(
        Some("xterm-256color"),
        [&path],
        None,
        Some(directory.path()),
        None,
    );
    process.expect_status("Ln 1, Col 1");
    process.send(b"\x04");
    process.expect_status("Ln 1, Col 4");
    process.send(b"\x04");
    process.expect_status("· 2 carets");
    wait_for(&mut process, [none; 4]);
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}
