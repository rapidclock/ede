//! Find with the scope Current session in the session of a server's folder.

use super::*;
use crate::ssh::files::Step;
use std::sync::Arc;

/// Only file transfer.
const NO_COMMANDS: &str = "Subsystem sftp internal-sftp\nForceCommand internal-sftp\n";

/// Sets this when it is dropped.
struct Set(Arc<AtomicBool>);

impl Drop for Set {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Desk {
    /// With the folder `site` on the server, which has these files.
    fn with_site(remote: Remote, files: &[(&str, &str)]) -> Self {
        let desk = Self::with(remote);
        for (name, text) in files {
            let path = desk.remote.path("site").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        desk
    }
}

impl Program {
    /// Type what to look for in the current session.
    #[track_caller]
    fn look_for(&mut self, text: &str) {
        self.command(Command::Find);
        self.write(text);
        self.click("Options");
        thread::sleep(crate::input::CLICK_INTERVAL);
        self.click("[Current tab]");
        self.sees(">Current session<");
    }

    /// The rows of the results list, without the marker.
    fn results(&self) -> Vec<String> {
        let lines = self.lines();
        let is_head = |line: &String| line.contains("┌ Find");
        let head = lines.iter().position(is_head).expect("the form");
        let left = lines[head].chars().take_while(|it| *it != '┌').count();
        let rows = lines[head + 1..].iter();
        let rows = rows.map(|line| line.chars().skip(left + 1).collect::<String>());
        let rows = rows.take_while(|row| !row.starts_with('─'));
        rows.map(|row| row[2..].split('│').next().unwrap().trim_end().to_owned())
            .collect()
    }

    /// The Summary of the search, all of it.
    #[track_caller]
    fn summary(&mut self) -> Vec<String> {
        thread::sleep(crate::input::CLICK_INTERVAL);
        self.click("[Summary]");
        self.until("no summary", |screen| screen.contains("Search Details"));
        self.dialog()
    }
}

const SITE: [(&str, &str); 5] = [
    ("a.txt", "a needle\n"),
    ("b.txt", "one\ntwo needle needle\n"),
    ("logs/c.txt", "needle\n"),
    ("none", "x"),
    (".git/config", "needle"),
];

/// C16: what the window says while the search goes on and when it is over, and
/// that a result opens its file.
#[test]
fn find_searches_the_folder_of_a_server() {
    for has_commands in [true, false] {
        let remote = match has_commands {
            true => Remote::with_programs(),
            false => Remote::with(|_| NO_COMMANDS.into()),
        };
        let Some(remote) = remote else { return };
        let desk = Desk::with_site(remote, &SITE);
        let go = desk.remote.path("../go");
        if has_commands {
            // `grep` waits when it is asked for what is in the files.
            desk.remote.program(
                "grep",
                &format!(
                    "case $* in *needle*) while [ ! -e '{}' ]; do sleep 0.02; done;; esac\n\
                     PATH=/bin:/usr/bin; exec grep \"$@\"",
                    go.display()
                ),
            );
        }
        let mut ede = desk.start();
        ede.open_site(&desk);
        ede.sees_tree(&["> .git", "> logs", "- a.txt", "- b.txt", "- none"]);
        ede.click_row("a.txt", 2);
        ede.sees("1 a needle");
        ede.has_loaded();
        // What is in a tab counts, and not what is on the server.
        ede.write("needle ");
        ede.sees("1 needle a needle");
        ede.look_for("needle");
        let goes_on = Arc::<AtomicBool>::default();
        // It is set also when the test fails, or the program would not end.
        let _end = Set(goes_on.clone());
        let held = goes_on.clone();
        let files = ede.hold().files().unwrap();
        files.at_each_step(move |step| {
            if step == Step::Search(1) {
                while !held.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(1));
                }
            }
            Ok(())
        });
        ede.click("[Find]");
        if has_commands {
            ede.sees("Searching on web1…");
            fs::write(&go, "").unwrap();
            ede.sees("Searching 1 file…");
        } else {
            ede.sees("Searching 1 file on web1 (reading each file)…");
        }
        goes_on.store(true, Ordering::Release);
        // From a tab to the first match after the cursor, then the other files.
        ede.sees("of 5 matches");
        // The text of a row comes later.
        let expected = [
            "1:1 a.txt  needle a needle",
            "1:10 a.txt  needle a needle",
            "1:1 logs/c.txt  needle",
        ];
        ede.until("no results", |_| ede.results() == expected);
        let summary = ede.summary();
        let way = if has_commands {
            "Files without a possible match were not read (picked by the server's"
        } else {
            "Every file was read over the connection"
        };
        for text in [
            "a.txt · 2 matches",
            "logs/c.txt · 1 match",
            "b.txt · 2 matches",
            way,
        ] {
            assert!(
                summary.iter().any(|line| line.contains(text)),
                "{summary:?}"
            );
        }
        ede.press(KeyCode::Esc);
        ede.sees(">Summary<");
        ede.click("1:1 logs/c.txt");
        ede.press(KeyCode::End);
        ede.sees("2:12 b.txt  two needle needle");
        ede.press(KeyCode::Enter);
        ede.sees("2 two needle needle");
        ede.sees("Ln 2, Col 12");
        assert!(ede.lines()[0].contains("b.txt"));
    }
}

/// C10: Replace All changes the files in tabs of their own, and the server has
/// the change when each is saved.
#[test]
fn replace_all_in_the_folder_of_a_server() {
    let Some(remote) = Remote::with_programs() else {
        return;
    };
    let desk = Desk::with_site(remote, &SITE);
    let site = desk.remote.path("site");
    let on_disk = || {
        SITE.map(|(name, _)| {
            let path = site.join(name);
            let modified = fs::metadata(&path).unwrap().modified().unwrap();
            (fs::read_to_string(&path).unwrap(), modified)
        })
    };
    let before = on_disk();
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["> .git", "> logs", "- a.txt", "- b.txt", "- none"]);
    ede.click_row("a.txt", 2);
    ede.sees("1 a needle");
    ede.look_for("needle");
    ede.click("[Find]");
    ede.sees("1 of 4 matches");
    ede.command(Command::Replace);
    ede.click("Replace: ");
    ede.write("pin");
    ede.sees("Replace: pin");
    ede.click("[Replace All]");
    ede.sees("Replace 4 matches in 1 tab and 2 unopened files?");
    thread::sleep(crate::input::CLICK_INTERVAL);
    ede.click("[Replace All]");
    ede.sees("1 a pin");
    ede.sees("4 occurrences processed; 3 changed documents");
    let first = ede.lines().remove(0);
    for name in ["* a.txt", "* c.txt", "* b.txt"] {
        assert!(first.contains(name), "{first}");
    }
    assert_eq!(on_disk(), before);
    ede.press(KeyCode::Esc);
    ede.command(Command::NextTab);
    ede.sees("1 pin");
    ede.command(Command::NextTab);
    ede.sees("2 two pin pin");
    // All of a file is one step.
    ede.command(Command::Undo);
    ede.sees("2 two needle needle");
    ede.command(Command::Redo);
    ede.sees("2 two pin pin");
    assert_eq!(on_disk(), before);
    ede.command(Command::Save);
    ede.sees("Saved");
    let after = on_disk();
    assert_eq!(after[1].0, "one\ntwo pin pin\n");
    assert!([0, 2, 3, 4].iter().all(|at| after[*at] == before[*at]));
}

/// C9: without a connection only the tabs are searched, and what is found
/// before the connection ends stays.
#[test]
fn find_without_a_connection() {
    let Some(remote) = Remote::with_programs() else {
        return;
    };
    let desk = Desk::with_site(remote, &SITE);
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["> .git", "> logs", "- a.txt", "- b.txt", "- none"]);
    ede.click_row("a.txt", 2);
    ede.sees("1 a needle");
    let line = "Files that are not open were not searched: not connected to web1";

    // It ends while the second file is read.
    let files = ede.hold().files().unwrap();
    let cut = files.clone();
    files.at_each_step(move |step| {
        // The other files are asked for at the same time.
        if step == Step::Search(1) {
            thread::sleep(Duration::from_millis(500));
            cut.cut();
        }
        Ok(())
    });
    ede.connections.pass(Duration::ZERO);
    ede.look_for("needle");
    ede.click("[Find]");
    ede.sees("1 of 2 matches");
    ede.until("it goes on", |screen| !screen.contains("Searching"));
    let summary = ede.summary();
    assert!(summary.iter().any(|row| row.contains(line)), "{summary:?}");
    assert!(
        summary
            .iter()
            .any(|row| row.contains("logs/c.txt · 1 match")),
        "{summary:?}"
    );
    ede.press(KeyCode::Esc);

    // And now nothing waits for it to come back.
    desk.remote.server.go();
    ede.tries_later();
    thread::sleep(crate::input::CLICK_INTERVAL);
    ede.click("[Find]");
    ede.sees("1 of 1 match");
    let summary = ede.summary();
    assert!(summary.iter().any(|row| row.contains(line)), "{summary:?}");
    ede.press(KeyCode::Esc);
    ede.command(Command::Replace);
    ede.click("Replace: ");
    ede.write("pin");
    ede.sees("Replace: pin");
    ede.click("[Replace All]");
    ede.sees("Replace 1 match in 1 tab and 0 unopened files?");
    ede.sees("Not connected to web1: files that are not open are not changed.");
    thread::sleep(crate::input::CLICK_INTERVAL);
    ede.click("[Replace All]");
    ede.sees("1 a pin");
}

/// The connection ends while the question is open: the files that Replace All
/// can not open have not changed.
#[test]
fn replace_all_after_the_connection_ended() {
    let Some(remote) = Remote::with_home("echo $$ >../served") else {
        return;
    };
    let desk = Desk::with_site(remote, &SITE);
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["> .git", "> logs", "- a.txt", "- b.txt", "- none"]);
    ede.click_row("a.txt", 2);
    ede.sees("1 a needle");
    ede.look_for("needle");
    ede.click("[Find]");
    ede.sees("1 of 4 matches");
    ede.command(Command::Replace);
    ede.click("Replace: ");
    ede.write("pin");
    ede.sees("Replace: pin");
    ede.click("[Replace All]");
    ede.sees("Replace 4 matches in 1 tab and 2 unopened files?");
    thread::sleep(crate::input::CLICK_INTERVAL);
    ede.lose(&desk);
    ede.click("[Replace All]");
    ede.sees("1 a pin");
    let summary = ede.summary();
    for name in ["logs/c.txt", "b.txt"] {
        let line = format!("{name} was not changed: Not connected to web1");
        assert!(summary.contains(&line), "{summary:?}");
    }
}

/// A server that ends its `grep` can leave files out. That is said, and Replace
/// All does not claim to know all that it will change.
///
/// The name that comes last is not taken, because nothing shows that it is whole.
/// Here it is that of the open file, whatever order the folder has.
#[test]
fn a_search_that_the_server_ended_early() {
    let Some(remote) = Remote::with_programs() else {
        return;
    };
    let desk = Desk::with_site(remote, &SITE);
    desk.remote.program(
        "grep",
        "case $* in *needle*) /usr/bin/grep \"$@\" | sort -r; kill -9 $$;; esac\n\
         exec /usr/bin/grep \"$@\"",
    );
    let mut ede = desk.start();
    ede.open_site(&desk);
    ede.sees_tree(&["> .git", "> logs", "- a.txt", "- b.txt", "- none"]);
    ede.click_row("a.txt", 2);
    ede.sees("1 a needle");
    ede.look_for("needle");
    ede.click("[Find]");
    ede.sees("1 of 4 matches");
    let summary = ede.summary();
    let line = "The search on web1 ended early: some files may be missing";
    assert!(summary.iter().any(|row| row == line), "{summary:?}");
    ede.press(KeyCode::Esc);
    ede.command(Command::Replace);
    ede.click("Replace: ");
    ede.write("pin");
    ede.sees("Replace: pin");
    ede.click("[Replace All]");
    ede.sees("Counting stopped; search again before replacing");
}
