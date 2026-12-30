//! Unsaved edits in a real terminal, after an ede that was killed or whose terminal
//! was closed.

use super::{PtyChild, instance_folders, support};
use nix::sys::signal::{Signal, kill};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// A folder with a profile and one file.
struct Desk {
    root: tempfile::TempDir,
}

impl Desk {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("notes.txt"), "file").unwrap();
        Self { root }
    }

    fn file(&self) -> PathBuf {
        self.root.path().join("notes.txt")
    }

    fn profile(&self) -> PathBuf {
        self.root.path().join("state")
    }

    fn start(&self) -> PtyChild {
        let profile = self.profile();
        PtyChild::editor_with_state(Some("xterm-256color"), [self.file()], Some(&profile))
    }

    /// The same, with `my ` typed before the text that the file has.
    #[track_caller]
    fn edited(&self) -> PtyChild {
        let mut process = self.start();
        process.expect_body("file", support::timeout());
        process.expect_ready();
        process.send(b"my ");
        process.expect_body("my file", support::timeout());
        process
    }

    #[track_caller]
    fn read(&self) -> String {
        fs::read_to_string(self.file()).unwrap()
    }

    /// Wait until the disk has the first edits. The list has its name only once they
    /// are in it.
    #[track_caller]
    fn wait_for_backup(&self) {
        until("no backup", || has_backup(&self.profile()));
    }

    /// Start again and see the edits there.
    #[track_caller]
    fn restored(&self) -> PtyChild {
        let mut process = self.start();
        process.expect_status("Restored your unsaved edits to notes.txt");
        process.expect_body("my file", support::timeout());
        process.expect("* notes.txt");
        process
    }
}

/// Wait until the disk has what is on screen, also when there was a backup before. ede
/// writes every five seconds. When nothing comes within two of these times, it has
/// written the edits before this began to look.
pub(super) fn wait_for_next_backup(profile: &Path) {
    let written = || -> u64 {
        let lists = instance_folders(profile).into_iter();
        let lists = lists.filter_map(|folder| fs::metadata(folder.join("backup")).ok());
        lists.map(|list| list.len()).sum()
    };
    let before = written();
    let end = Instant::now() + Duration::from_secs(10);
    while written() == before && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn has_backup(profile: &Path) -> bool {
    let instances = instance_folders(profile);
    instances
        .iter()
        .any(|folder| folder.join("backup").exists())
}

#[track_caller]
fn until(what: &str, mut is_so: impl FnMut() -> bool) {
    let deadline = Instant::now() + support::timeout();
    while !is_so() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[track_caller]
fn quit(mut process: PtyChild) {
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
}

/// C25: what was typed is there again after a crash, and one Undo gives the file.
#[test]
fn unsaved_edits_come_back_after_a_crash() {
    let desk = Desk::new();
    let mut process = desk.edited();
    desk.wait_for_backup();
    kill(process.editor_pid(), Signal::SIGKILL).unwrap();
    process.wait();
    assert_eq!(desk.read(), "file");

    let mut process = desk.restored();
    process.send(b"\x1a");
    process.expect_absent("my file");
    process.send(b"\x19");
    process.expect_body("my file", support::timeout());
    process.send(b"\x13");
    process.expect_status("Saved");
    assert_eq!(desk.read(), "my file");
    quit(process);

    let mut process = desk.start();
    process.expect_body("my file", support::timeout());
    process.expect_ready();
    process.expect_absent("* notes.txt");
    quit(process);
    assert!(instance_folders(&desk.profile()).is_empty());
}

/// C25: the file was changed after the crash. A save does not write over it.
#[test]
fn a_file_that_was_changed_after_the_crash_is_not_overwritten() {
    let desk = Desk::new();
    let mut process = desk.edited();
    desk.wait_for_backup();
    kill(process.editor_pid(), Signal::SIGKILL).unwrap();
    process.wait();
    fs::write(desk.file(), "theirs").unwrap();

    let mut process = PtyChild::editor_with_state(
        Some("xterm-256color"),
        std::iter::empty::<&str>(),
        Some(&desk.profile()),
    );
    process.expect_status("in the session Session 1");
    process.open_sessions();
    process.expect("1 kept edit");
    // Down and Enter, as the session is the second one.
    process.send(b"\x1b[B\r");
    process.expect_body("my file", support::timeout());
    process.send(b"\x13");
    process.expect("Save conflict");
    process.send(b"\x1b");
    process.expect_absent("Save conflict");
    assert_eq!(desk.read(), "theirs");
    process.send(b"\x11");
    process.expect_quit_confirmation("notes.txt");
    process.click_label("[Discard]", 1);
    assert!(process.wait().success());
    process.assert_restored();
    assert_eq!(desk.read(), "theirs");
    assert!(instance_folders(&desk.profile()).is_empty());
}

/// C25, C8: the terminal is closed right after typing.
#[test]
fn unsaved_edits_come_back_after_the_terminal_was_closed() {
    for signal in [None, Some(Signal::SIGHUP), Some(Signal::SIGTERM)] {
        let desk = Desk::new();
        let mut process = desk.edited();
        let pid = process.editor_pid();
        if let Some(signal) = signal {
            kill(pid, signal).unwrap();
            assert_eq!(process.wait().code(), Some(128 + signal as i32));
            process.assert_restored();
        } else {
            process.close_terminal();
            until("ede goes on", || kill(pid, None).is_err());
        }
        assert_eq!(desk.read(), "file");
        quit_discarding(desk.restored());
        assert!(instance_folders(&desk.profile()).is_empty());
    }
}

#[track_caller]
fn quit_discarding(mut process: PtyChild) {
    process.send(b"\x11");
    process.expect_quit_confirmation("notes.txt");
    process.click_label("[Discard]", 1);
    assert!(process.wait().success());
    process.assert_restored();
}
