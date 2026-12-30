//! Save All in a real terminal: from the menu, with its shortcut, and at Quit.

use super::{PtyChild, run_action, support};
use std::path::{Path, PathBuf};

/// An ede with these files open, each with its name as text.
#[track_caller]
fn start(folder: &Path, names: &[&str]) -> (Vec<PathBuf>, PtyChild) {
    let paths: Vec<_> = names.iter().map(|name| folder.join(name)).collect();
    for (path, name) in paths.iter().zip(names) {
        std::fs::write(path, name).unwrap();
    }
    let mut process = PtyChild::editor_with_args(Some("xterm-256color"), &paths);
    process.expect_body(names[0], support::timeout());
    process.expect_ready();
    (paths, process)
}

/// Go through all tabs, from the first one, which is on screen, and back to it. Type
/// into those that are to be edited. Keys do that and not clicks, because a tab that
/// loads can move under the pointer.
#[track_caller]
fn edit(process: &mut PtyChild, tabs: &[(&str, bool)]) {
    for (name, is_edited) in tabs {
        process.expect_active_tab(name);
        process.expect_body(name, support::timeout());
        process.expect_ready();
        if *is_edited {
            process.send(b"mine ");
            process.expect_body(&format!("mine {name}"), support::timeout());
        }
        process.send(b"\x1b[19~");
    }
    process.expect_active_tab(tabs[0].0);
    process.expect_ready();
}

#[track_caller]
fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

/// C17: Save All from the menu, then with its shortcut. What it could not save is
/// listed, and shown from there.
#[test]
fn save_all_from_the_menu_and_with_its_shortcut() {
    let directory = tempfile::tempdir().unwrap();
    let (paths, mut process) = start(directory.path(), &["one.txt", "two.txt", "three.txt"]);
    let edits = |two| [("one.txt", true), ("two.txt", two), ("three.txt", !two)];
    edit(&mut process, &edits(false));
    run_action(&mut process, "File", 5);
    process.expect_status("Saved 2 files");
    assert_eq!(read(&paths[0]), "mine one.txt");
    assert_eq!(read(&paths[1]), "two.txt");
    assert_eq!(read(&paths[2]), "mine three.txt");

    edit(&mut process, &edits(true));
    std::fs::write(&paths[0], "theirs").unwrap();
    // What a terminal sends for Ctrl+Alt+S.
    process.send(b"\x1b\x13");
    process.expect("┌ Not saved");
    process.expect("Saved 1 file. 1 Tab still has unsaved changes:");
    process.expect("one.txt — changed on disk");
    process.expect(">Close<");
    assert_eq!(read(&paths[0]), "theirs");
    assert_eq!(read(&paths[1]), "mine two.txt");
    process.click_label("[Show Tab]", 1);
    process.expect_absent("┌ Not saved");
    process.expect_active_tab("one.txt");
    process.expect_body("mine mine one.txt", support::timeout());
    process.send(b"\x13");
    process.expect("Save conflict");
    process.send(b"\x1b");
    process.expect_absent("Save conflict");
    process.send(b"\x11");
    process.expect_quit_confirmation("one.txt");
    process.click_label("[Discard]", 1);
    assert!(process.wait().success());
    process.assert_restored();
    assert_eq!(read(&paths[0]), "theirs");
}

/// C17: Quit with unsaved files in two sessions takes one answer for each.
#[test]
fn quit_saves_all_of_two_sessions() {
    let directory = tempfile::tempdir().unwrap();
    let (mut paths, mut process) = start(directory.path(), &["one.txt", "two.txt"]);
    edit(&mut process, &[("one.txt", true), ("two.txt", true)]);
    process.open_sessions();
    process.expect("┌ Sessions");
    process.click_label("[New]", 1);
    process.expect("New session");
    process.send(b"Docs\r");
    process.expect_absent("New session");
    for name in ["three.txt", "four.txt"] {
        let path = directory.path().join(name);
        std::fs::write(&path, name).unwrap();
        process.send(b"\x0f");
        process.expect("Path");
        process.send(path.as_os_str().as_encoded_bytes());
        process.send(b"\r");
        process.expect_active_tab(name);
        process.expect_body(name, support::timeout());
        process.expect_ready();
        paths.push(path);
    }
    edit(&mut process, &[("four.txt", true), ("three.txt", true)]);
    process.send(b"\x11");
    process.expect_quit_confirmation("one.txt");
    process.expect("Save All saves the 2 unsaved");
    process.click_label("[Save All]", 1);
    process.expect_quit_confirmation("three.txt");
    assert_eq!(read(&paths[1]), "mine two.txt");
    assert_eq!(read(&paths[2]), "three.txt");
    // A click right after another one there would be a double click.
    process.click_label_until("[Save All]", "EDE_EXIT:0");
    assert!(process.wait().success());
    process.assert_restored();
    for path in &paths {
        let name = path.file_name().unwrap().to_str().unwrap();
        assert_eq!(read(path), format!("mine {name}"));
    }
}
