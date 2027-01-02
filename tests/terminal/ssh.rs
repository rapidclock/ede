//! Logging in to a server, by the whole program: with the real `ssh` and a
//! real `sshd` on this computer, and with a script in the place of `ssh` for
//! what such a server can not be made to do.

use super::{PtyChild, support};
use nix::{
    errno::Errno,
    sys::signal::{Signal, kill},
    unistd::{Pid, getuid},
};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU32, Ordering},
    thread,
    time::{Duration, Instant},
};
use support::sshd::{Server, make_program, user};

/// The start of a script that stands in for `ssh`. What follows it runs for a
/// login, with `$answer` empty and these commands:
///
/// - `ask QUESTION` asks, and leaves the answer in `$answer`;
/// - `greet` is a login that succeeds. It allows no commands;
/// - `serve` waits until ede ends the connection.
const STAND_IN: &str = r#"#!/bin/sh
if [ "$1" = -V ]; then echo 'OpenSSH_9.6' >&2; exit; fi
for argument; do
    case $argument in ControlPath=*) socket=${argument#*=};; esac
    [ "$argument" = -G ] || continue
    printf 'user rt\nhostname h\nport 22\nuserknownhostsfile /k\n'
    exit
done
case $* in *' sh') exit 1;; esac
ask() { answer=$("$SSH_ASKPASS" "$1"); }
greet() { : >"$socket"; printf '\0\0\0\5\2\0\0\0\3'; }
serve() { cat >/dev/null; }
"#;

/// ede with a home of its own and a program in the place of `ssh`.
struct Desk {
    root: tempfile::TempDir,
}

impl Desk {
    /// `ssh` is the script that ede finds under that name, and `settings` the
    /// settings of the target `web1`.
    fn new(ssh: &str, settings: &str) -> Self {
        // Not below `TMPDIR`, which on a Mac is too long for a socket.
        let root = tempfile::Builder::new()
            .prefix("e")
            .rand_bytes(4)
            .tempdir_in("/tmp")
            .unwrap();
        let desk = Self { root };
        for folder in ["bin", "config/ede", "run"] {
            fs::create_dir_all(desk.path(folder)).unwrap();
        }
        fs::write(
            desk.path("config/ede/config.toml"),
            format!("[[ssh.targets]]\nname = \"web1\"\n{settings}"),
        )
        .unwrap();
        make_program(&desk.path("bin/ssh"), ssh);
        // Everything ede can choose for its own files is in the folder of the
        // test. `exec` keeps the process.
        let start = format!(
            "#!/bin/sh\nPATH='{bin}':$PATH XDG_RUNTIME_DIR='{run}' exec '{ede}' \"$@\"\n",
            bin = desk.path("bin").display(),
            run = desk.path("run").display(),
            ede = env!("CARGO_BIN_EXE_ede"),
        );
        make_program(&desk.path("bin/ede"), &start);
        desk
    }

    /// With the real `ssh` and a target for this server.
    fn real(server: &Server) -> Self {
        Self::with_real_ssh(&format!(
            "host = \"127.0.0.1\"\nport = {port}\n\n[ssh.targets.options]\n\
             IdentityFile = \"{key}\"\nIdentitiesOnly = \"yes\"\nIdentityAgent = \"none\"\n\
             UserKnownHostsFile = \"{known}\"\n",
            port = server.port(),
            key = server.key(),
            known = server.path("known").display(),
        ))
    }

    /// With the real `ssh`, of which every process is noted.
    fn with_real_ssh(settings: &str) -> Self {
        let desk = Self::new("", settings);
        let found = Command::new("sh")
            .args(["-c", "command -v ssh"])
            .output()
            .unwrap();
        let ssh = String::from_utf8(found.stdout).unwrap();
        make_program(
            &desk.path("bin/ssh"),
            &format!(
                "#!/bin/sh\necho $$ >>'{pids}'\nexec '{ssh}' \"$@\"\n",
                pids = desk.path("pids").display(),
                ssh = ssh.trim(),
            ),
        );
        desk
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// Start ede with these arguments.
    fn start(&self, arguments: &[&str]) -> PtyChild {
        let mut process = PtyChild::other_editor(
            self.path("bin/ede").as_os_str(),
            Some("xterm-256color"),
            arguments,
            Some(&self.path("state")),
            Some(&self.path("config")),
            None,
        );
        process.resize(100, 30);
        process
    }

    /// Start ede and show the page of the target.
    fn open(&self) -> PtyChild {
        let mut process = self.start(&[]);
        process.expect("New Scratch");
        process.send(b"\x1b[15~");
        process.expect("Show line numbers");
        process.click_label("[SSH]", 1);
        process.expect("SSH › Targets");
        process.click_label_until("web1", "SSH › Targets › web1");
        process.expect("[Test]");
        process
    }

    /// Wait until none of the noted `ssh` processes is left.
    #[track_caller]
    fn wait_for_ssh(&self) {
        let pids = fs::read_to_string(self.path("pids")).unwrap();
        // For `-V`, for `-G`, and for the login.
        assert!(pids.lines().count() >= 3, "{pids}");
        for pid in pids.lines() {
            let pid = Pid::from_raw(pid.parse().unwrap());
            wait_until(&format!("ssh {pid} is left"), || {
                kill(pid, None) == Err(Errno::ESRCH)
            });
        }
    }
}

#[track_caller]
fn wait_until(what: &str, mut is_so: impl FnMut() -> bool) {
    let deadline = support::deadline();
    while !is_so() {
        assert!(Instant::now() < deadline, "{what}");
        thread::sleep(Duration::from_millis(10));
    }
}

/// As the user does before they answer. ede takes no key for an answer that comes
/// sooner, or within half a second after a key for what was there before.
fn read_the_question() {
    thread::sleep(Duration::from_millis(600));
}

/// Leave Settings, and ede right after it.
#[track_caller]
fn quit(process: &mut PtyChild) {
    process.click_label("[Exit]", 1);
    process.expect_absent("Settings ·");
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// Whether a program with these arguments runs on this computer.
fn runs(command: &str) -> bool {
    let list = Command::new("ps").args(["-A", "-o", "args="]).output();
    let list = String::from_utf8_lossy(&list.unwrap().stdout).into_owned();
    list.lines().any(|line| line.trim() == command)
}

/// Check C16: a target is tested from its page, the new server is accepted,
/// and the page says how it went.
#[test]
fn ssh_test_logs_in() {
    let Some(server) = Server::plain() else {
        return;
    };
    let desk = Desk::real(&server);
    let mut process = desk.open();
    process.click_label("[Test]", 1);
    process.expect("SSH: web1 · New server");
    process.expect("The authenticity of host");
    process.click_label("[Accept and Connect]", 1);
    process.expect(&format!("Logged in to web1 as {}.", user()));
    process.expect("Commands on the server: allowed.");
    process.expect(">Test<");
    // The connection has ended, also while ede is open.
    server.wait_until_idle();
    desk.wait_for_ssh();
    // The name can be written as a hash there.
    let known = fs::read_to_string(server.path("known")).unwrap();
    let key = fs::read_to_string(server.path("host.pub")).unwrap();
    let key = key.split(' ').nth(1).unwrap();
    assert!(known.contains(key), "{known}");
    quit(&mut process);
    process.assert_restored();
}

/// Check C12: whether ede ends as usual or is killed, no `ssh` of it stays,
/// and the command that was running on the server ends too.
#[test]
fn ssh_leaves_nothing_behind() {
    // A number of its own, by which the program is found.
    static SECONDS: AtomicU32 = AtomicU32::new(0);
    for is_killed in [false, true] {
        let number = std::process::id() * 10 + SECONDS.fetch_add(1, Ordering::Relaxed);
        let sleep = format!("sleep 6{number}");
        let folder = tempfile::tempdir().unwrap();
        let shell = folder.path().join("shell");
        // On this server the command by which ede tries whether there are
        // commands takes long. File transfer is left as it is.
        make_program(
            &shell,
            &format!(
                "#!/bin/sh\ncase $SSH_ORIGINAL_COMMAND in *sftp*) printf '\\0\\0\\0\\5\\2\\0\\0\\0\\3'\n\
                 exec cat >/dev/null;; esac\nwhile IFS= read -r line; do case $line in\n\
                 'echo '*) echo '{sleep} </dev/null &';; *) printf '%s\\n' \"$line\";; esac\n\
                 done | sh\n"
            ),
        );
        let options = format!(
            "Subsystem sftp internal-sftp\nForceCommand {}\n",
            shell.display()
        );
        let Some(server) = Server::start(&options) else {
            return;
        };
        let desk = Desk::real(&server);
        server.make_known(&server.path("known"), &server.host());
        let mut process = desk.open();
        process.click_label("[Test]", 1);
        process.expect("Testing web1…");
        wait_until("the command never ran", || runs(&sleep));
        if is_killed {
            kill(process.editor_pid(), Signal::SIGKILL).unwrap();
        } else {
            quit(&mut process);
        }
        desk.wait_for_ssh();
        wait_until("the command is left", || !runs(&sleep));
        server.wait_until_idle();
    }
}

/// Check C12 for a login that is not done: `ssh` does not look at its input
/// then, so on Linux the system ends it with ede. The server here greets and
/// then says nothing more.
#[cfg(target_os = "linux")]
#[test]
fn ssh_ends_with_an_ede_that_is_killed_during_a_login() {
    use std::{io::Write, net::TcpListener};

    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let desk = Desk::with_real_ssh(&format!("host = \"127.0.0.1\"\nport = {port}\n"));
    let mut process = desk.open();
    process.click_label("[Test]", 1);
    silent.set_nonblocking(true).unwrap();
    let mut connection = None;
    wait_until("ssh never came", || {
        connection = connection.take().or(silent.accept().ok());
        connection.is_some()
    });
    let (mut connection, _) = connection.unwrap();
    connection.write_all(b"SSH-2.0-silent\r\n").unwrap();
    process.expect("Testing web1…");
    kill(process.editor_pid(), Signal::SIGKILL).unwrap();
    desk.wait_for_ssh();
}

/// The same for the `ssh -G` that reads the settings before a login. A shared folder
/// or a command in the config can hold it up.
#[cfg(target_os = "linux")]
#[test]
fn ssh_ends_with_an_ede_that_is_killed_as_it_reads_the_config() {
    let desk = Desk::new("", "");
    let pid = desk.path("pid");
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = -V ]; then echo 'OpenSSH_9.6' >&2; exit; fi\n\
         echo $$ >'{pid}.new'; mv '{pid}.new' '{pid}'\nexec sleep 1000\n",
        pid = pid.display()
    );
    make_program(&desk.path("bin/ssh"), &script);
    let mut process = desk.open();
    process.click_label("[Test]", 1);
    wait_until("ssh never came", || pid.exists());
    let ssh = fs::read_to_string(&pid).unwrap();
    let ssh = Pid::from_raw(ssh.trim().parse().unwrap());
    assert_eq!(kill(ssh, None), Ok(()));
    kill(process.editor_pid(), Signal::SIGKILL).unwrap();
    wait_until("ssh is left", || kill(ssh, None) == Err(Errno::ESRCH));
}

/// Check C13: `ssh` has no terminal, on which it could ask or write by itself.
#[test]
fn ssh_has_no_terminal() {
    let look = r#"
if (echo "this is on the screen" >/dev/tty) 2>/dev/null; then echo open; else echo closed; fi
"#;
    let desk = Desk::new("", "");
    let found = desk.path("found");
    let script = format!("{STAND_IN}({look}) >'{}'\ngreet\nserve\n", found.display());
    make_program(&desk.path("bin/ssh"), &script);
    let mut process = desk.open();
    process.click_label("[Test]", 1);
    process.expect("Logged in to web1 as rt.");
    process.expect("Commands on the server: not allowed");
    process.expect(">Test<");
    assert_eq!(fs::read_to_string(&found).unwrap(), "closed\n");
    let written = b"this is on the screen";
    assert!(memchr::memmem::find(&process.output, written).is_none());
    quit(&mut process);

    // The same program does reach a terminal that it has.
    let mut control = PtyChild::spawn(Command::new(desk.path("bin/ssh")));
    control.expect("this is on the screen");
    wait_until("no answer", || {
        fs::read_to_string(&found).is_ok_and(|text| text == "open\n")
    });
}

/// Two halves of a password that no other text holds.
const TYPED: &str = "q7Vw2xLr9TzK";
const PASTED: &str = "m4Hc8NbY3sGd";

fn holds_any(bytes: &[u8], texts: &[&str]) -> bool {
    let finds = |text: &&str| memchr::memmem::find(bytes, text.as_bytes()).is_some();
    texts.iter().any(finds)
}

/// Every file below `folder` whose content holds one of these texts.
fn files_with(folder: &Path, texts: &[&str]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            found.extend(files_with(&path, texts));
        } else if kind.is_file() && holds_any(&fs::read(&path).unwrap(), texts) {
            found.push(path);
        }
    }
    found
}

/// None of these texts is on the screen of ede, or in a file that it has made.
#[track_caller]
fn assert_nowhere(desk: &Desk, process: &PtyChild, texts: &[&str]) {
    for folder in [&desk.root, process.temporary.as_ref().unwrap()] {
        assert_eq!(files_with(folder.path(), texts), Vec::<PathBuf>::new());
    }
    assert!(!holds_any(&process.output, texts));
}

/// Checks C6 and C14: a password that is remembered is in no file, in no
/// command line and in no environment, and no other program of the user can
/// read ede's memory. What ede starts afterwards still works.
#[test]
fn ssh_password_is_in_memory_only() {
    let desk = Desk::new("", "");
    let (seen, asked) = (desk.path("seen"), desk.path("asked"));
    // The stand-in tells what it can see of itself, and how long the answer is.
    let script = format!(
        "{STAND_IN}ps -A -E -o args= 2>/dev/null >>'{seen}' || ps -A -o args= >>'{seen}'\n\
         env >>'{seen}'\nask \"rt@h's password: \"\necho \"${{#answer}}\" >>'{asked}'\n\
         greet\nserve\n",
        seen = seen.display(),
        asked = asked.display(),
    );
    make_program(&desk.path("bin/ssh"), &script);
    let file = desk.path("notes.md");
    fs::write(&file, "# Heading\n\nText\n").unwrap();
    let mut process = desk.open();
    process.click_label("[Test]", 1);
    process.expect("SSH: web1 · Password");
    read_the_question();
    process.send(TYPED.as_bytes());
    process.expect(&"*".repeat(TYPED.len()));
    process.send(format!("\x1b[200~{PASTED}\x1b[201~").as_bytes());
    process.expect(&"*".repeat(TYPED.len() + PASTED.len()));
    process.send(b"\r");
    process.expect("Logged in to web1 as rt.");
    process.expect("Remembered until ede closes: password");
    // Now it is given from memory.
    process.expect(">Test<");
    fs::remove_file(&seen).unwrap();
    process.send(b"\r");
    wait_until("no second login", || {
        fs::read_to_string(&asked).unwrap().lines().count() == 2
    });
    process.expect("Logged in to web1 as rt.");
    process.expect(">Test<");
    let length = (TYPED.len() + PASTED.len()).to_string();
    let answers = fs::read_to_string(&asked).unwrap();
    assert_eq!(answers.lines().collect::<Vec<_>>(), [&length, &length]);
    assert!(fs::read_to_string(&seen).unwrap().contains("bin/ssh"));

    let nowhere = |process: &PtyChild| assert_nowhere(&desk, process, &[TYPED, PASTED]);
    nowhere(&process);
    let pid = process.editor_pid();
    let list = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "args="])
        .output();
    assert!(!holds_any(&list.unwrap().stdout, &[TYPED, PASTED]));
    if cfg!(target_os = "linux") {
        for name in ["mem", "environ"] {
            let path = format!("/proc/{pid}/{name}");
            if getuid().is_root() {
                eprintln!("Skipped: the administrator may read {path}");
                continue;
            }
            let error = fs::File::open(&path).expect_err(&path);
            assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied, "{path}");
        }
    }

    // The program that colors text is started by an ede that nobody can look
    // into now.
    process.click_label("[Exit]", 1);
    process.expect_absent("Settings ·");
    process.send(b"\x0f");
    process.expect("Open file");
    process.send(format!("\t\x1b[200~{}\x1b[201~\r", file.display()).as_bytes());
    process.expect("# Heading");
    super::syntax_color(&mut process, 2, 0, vt100::Color::Idx(13));
    process.send(b"\x11");
    assert!(process.wait().success());
    nowhere(&process);
}

/// Check C19 of server files: from the File menu to a saved file of a server
/// that nobody has logged in to before.
#[test]
fn ssh_server_file_is_opened_from_the_menu_and_saved() {
    let Some(server) = Server::plain() else {
        return;
    };
    let desk = Desk::real(&server);
    let notes = server.path("notes.txt");
    fs::write(&notes, "one\n").unwrap();
    let notes = notes.canonicalize().unwrap();
    let mut process = desk.start(&[]);
    process.expect("New Scratch");
    process.click_label("[Menu]", 1);
    process.click_label_until("Open Remote…", "Pick an SSH server");
    process.expect("ede target");
    process.send(b"\r");
    process.expect("SSH: web1 · New server");
    process.click_label("[Accept and Connect]", 1);
    process.expect(&format!("Server web1  {}@127.0.0.1", user()));
    process.expect("[Change]");
    process.click_label("Path ", 1);
    process.send(b"\x01");
    process.send(notes.display().to_string().as_bytes());
    process.expect("notes.txt");
    process.send(b"\r");
    process.expect("Opened notes.txt in a new Session on web1");
    process.expect("[Session 1 @ web1]");
    process.send(b"more ");
    process.expect("more one");
    process.send(b"\x13");
    process.expect("Saved notes.txt to web1");
    assert_eq!(fs::read(&notes).unwrap(), b"more one\n");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
    server.wait_until_idle();
    desk.wait_for_ssh();
}

/// Check C19 of server files: a launch with addresses. The questions of `ssh`
/// come over the empty session, and a bad address starts nothing.
#[test]
fn ssh_addresses_open_at_launch() {
    let Some(server) = Server::plain() else {
        return;
    };
    let desk = Desk::real(&server);
    let mut addresses = Vec::new();
    for (name, text) in [("one.md", "# one"), ("two.txt", "two")] {
        let path = server.path(name);
        fs::write(&path, text).unwrap();
        addresses.push(format!(
            "ssh://web1{}",
            path.canonicalize().unwrap().display()
        ));
    }
    let mut process = desk.start(&["README.md", &addresses[0]]);
    process.expect("ede: files on this computer and on web1 cannot be opened together");
    assert_eq!(process.wait().code(), Some(2));
    assert!(!desk.path("pids").exists());

    let mut process = desk.start(&[&addresses[0], &addresses[1]]);
    process.expect("SSH: web1 · New server");
    process.click_label("[Accept and Connect]", 1);
    process.expect("[Session 1 @ web1]");
    process.expect("two.txt ×");
    process.expect("1 # one");
    // It is highlighted like any other file.
    crate::syntax_color(&mut process, 2, 2, vt100::Color::Idx(13));
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
    server.wait_until_idle();
    desk.wait_for_ssh();
}

/// Check C16 of server folders: from the File menu to a folder of a server, in
/// whose panel a file is renamed, a new one is made, and that one is deleted.
#[test]
fn ssh_server_folder_is_opened_from_the_menu_and_changed() {
    let Some(server) = Server::plain() else {
        return;
    };
    let desk = Desk::real(&server);
    let site = server.path("site");
    fs::create_dir_all(site.join("logs")).unwrap();
    fs::write(site.join("README.md"), "# site\n").unwrap();
    let site = site.canonicalize().unwrap();
    let mut process = desk.start(&[]);
    process.expect("New Scratch");
    process.click_label("[Menu]", 1);
    process.click_label_until("Open Remote…", "Pick an SSH server");
    process.expect("ede target");
    process.send(b"\r");
    process.expect("SSH: web1 · New server");
    process.click_label("[Accept and Connect]", 1);
    process.expect(&format!("Server web1  {}@127.0.0.1", user()));
    process.expect("[Change]");
    process.click_label("Path ", 1);
    process.send(b"\x01");
    process.send(site.display().to_string().as_bytes());
    process.expect("  README.md");
    process.click_label("[Open Folder]", 1);
    process.expect("Opened site in a new Session on web1");
    process.expect("site @ web1           [⚙]");
    process.expect("> logs");

    // The stem is selected in the field, so typing replaces only `README`.
    process.click_label("- README.md", 1);
    process.send(b"\x12");
    process.send(b"NOTES\r");
    process.expect("- NOTES.md");
    wait_until("the file kept its name", || {
        !site.join("README.md").exists()
    });
    assert_eq!(fs::read(site.join("NOTES.md")).unwrap(), b"# site\n");

    // Shift+F10 opens the menu for the selection, and Enter picks New File.
    process.send(b"\x1b[21;2~");
    process.expect("New Folder");
    process.send(b"\r");
    process.send(b"todo.txt\r");
    process.expect("todo.txt ×");
    process.expect("- todo.txt");
    process.expect("Ln 1, Col 1 ");
    process.send(b"buy tea");
    process.expect("1 buy tea");
    process.send(b"\x13");
    process.expect("Saved todo.txt to web1");
    assert_eq!(fs::read(site.join("todo.txt")).unwrap(), b"buy tea");

    process.click_label("- todo.txt", 1);
    process.send(b"\x1b[3~");
    process.expect("Delete on web1");
    process.expect("Delete the file todo.txt?");
    process.click_label("[Delete]", 1);
    process.expect_deleted("Deleted todo.txt on web1.");
    process.expect_absent("- todo.txt");
    assert!(!site.join("todo.txt").exists());
    assert!(site.join("NOTES.md").exists());
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
    server.wait_until_idle();
    desk.wait_for_ssh();
}

/// Check C7 of the search on a server: whether ede ends as usual or is killed
/// in the middle of a search, the programs that looked for it on the server
/// end too.
#[test]
fn ssh_search_on_a_server_ends_with_ede() {
    for (is_killed, number) in [(false, 7), (true, 8)] {
        // A number of its own, by which the program is found.
        let sleep = format!("sleep {number}{}", std::process::id());
        let programs = tempfile::tempdir().unwrap();
        // The `grep` that looks for the text takes long.
        make_program(
            &programs.path().join("grep"),
            &format!(
                "#!/bin/sh\nPATH=/usr/bin:/bin\ncase $* in *needle*) exec {sleep};; esac\n\
                 exec grep \"$@\"\n"
            ),
        );
        let options = format!(
            "Subsystem sftp internal-sftp\nSetEnv PATH={}:/usr/bin:/bin\n",
            programs.path().display()
        );
        let Some(server) = Server::start(&options) else {
            return;
        };
        let desk = Desk::real(&server);
        server.make_known(&server.path("known"), &server.host());
        let site = server.path("site");
        fs::create_dir(&site).unwrap();
        fs::write(site.join("a.txt"), "a needle\n").unwrap();
        let address = format!("ssh://web1{}/", site.canonicalize().unwrap().display());
        let mut process = desk.start(&[&address]);
        process.expect("- a.txt");
        process.expect("site @ web1           [⚙]");
        super::find_in_session(&mut process, "needle");
        process.expect("Searching ");
        wait_until("nothing looked for it", || runs(&sleep));
        if is_killed {
            kill(process.editor_pid(), Signal::SIGKILL).unwrap();
        } else {
            process.send(b"\x11");
            assert!(process.wait().success());
            process.assert_restored();
        }
        desk.wait_for_ssh();
        wait_until("the program is left", || !runs(&sleep));
        server.wait_until_idle();
    }
}

/// Check C17 of the search on a server: the folder of a server is searched and
/// a result opened, and a file there is followed.
#[test]
fn ssh_server_folder_is_searched_and_a_log_followed() {
    let Some(server) = Server::plain() else {
        return;
    };
    let desk = Desk::real(&server);
    server.make_known(&server.path("known"), &server.host());
    let site = server.path("site");
    fs::create_dir_all(site.join("sub")).unwrap();
    fs::write(site.join("a.txt"), "nothing\n").unwrap();
    fs::write(site.join("sub/deep.txt"), "x needle needle\n").unwrap();
    let log = server.path("site/sub/today.log");
    fs::write(&log, "first line\n").unwrap();
    let site = site.canonicalize().unwrap();
    let mut process = desk.start(&[&format!("ssh://web1{}/", site.display())]);
    process.expect("- a.txt");
    process.expect("site @ web1           [⚙]");
    super::find_in_session(&mut process, "needle");
    process.expect("2 matches in 1 unopened file");
    process.click_label_until("1:3 sub/deep.txt", "deep.txt ×");
    process.expect("1 x needle needle");
    process.expect("Ln 1, Col 3");
    process.send(b"\x1b");
    process.expect_absent("Options");

    process.click_label("[Menu]", 1);
    process.click_label_until("Streams", "Follow Remote File…");
    process.click_label_until("Follow Remote File…", "Server web1  ");
    process.expect("  today.log");
    process.click_label("  today.log", 2);
    process.expect("today.log ×");
    process.expect("1 first line");
    process.expect("Waiting for more");
    let mut file = fs::File::options().append(true).open(&log).unwrap();
    file.write_all(b"second line\n").unwrap();
    process.expect("2 second line");
    process.send(b"\x11");
    process.expect("discard retained stream history");
    process.send(b"\x1b[Z\r");
    assert!(process.wait().success());
    process.assert_restored();
    server.wait_until_idle();
    desk.wait_for_ssh();
}

/// Check C16 of server folders: a launch with the address of a folder, which
/// has to be the only one.
#[test]
fn ssh_folder_address_opens_at_launch() {
    let Some(server) = Server::plain() else {
        return;
    };
    let desk = Desk::real(&server);
    let logs = server.path("site/logs");
    fs::create_dir_all(&logs).unwrap();
    fs::write(logs.join("today.log"), "all is well\n").unwrap();
    let site = server.path("site").canonicalize().unwrap();
    let address = format!("ssh://web1{}", site.display());

    let mut process = desk.start(&[&address]);
    process.expect("SSH: web1 · New server");
    process.click_label("[Accept and Connect]", 1);
    process.expect("site @ web1           [⚙]");
    process.expect("> logs");
    // Ctrl+T goes to the panel, and Right shows what is in the folder.
    process.send(b"\x14\x1b[C");
    process.expect("v logs");
    process.expect("- today.log");
    process.send(b"\x1b[C\r");
    process.expect("1 all is well");
    process.expect("today.log ×");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
    server.wait_until_idle();

    // The `/` says that it is a folder, so no server has to be asked.
    let address = format!("{address}/");
    let mut process = desk.start(&[&address, &address]);
    process.expect("ede: open one folder at a time");
    assert_eq!(process.wait().code(), Some(2));
    desk.wait_for_ssh();
}

/// Check C16 of dropped connections, in real time: a server that is gone for a
/// moment, and one that is gone for ten seconds in which the user saves.
#[test]
fn ssh_connection_comes_back() {
    let Some(server) = Server::plain() else {
        return;
    };
    let desk = Desk::real(&server);
    let notes = server.path("notes.txt");
    fs::write(&notes, "one\n").unwrap();
    let address = format!("ssh://web1{}", notes.canonicalize().unwrap().display());
    let mut process = desk.start(&[&address]);
    process.expect("SSH: web1 · New server");
    process.click_label("[Accept and Connect]", 1);
    process.expect("[Session 1 @ web1]");
    process.expect("1 one");
    // Said once the file is open. It would cover the news of a connection
    // that is cut between the text on screen and this.
    process.expect("Opened notes.txt in a new Session on web1");

    server.go();
    process.expect("Connection to web1 lost: ");
    process.expect("[Session 1 @ web1 (reconnecting)]");
    server.come_back();
    process.expect("Reconnected to web1 after ");
    process.expect("[Session 1 @ web1] ");

    let gone = Instant::now();
    server.go();
    process.expect("Connection to web1 lost: ");
    process.send(b"more ");
    process.expect("more one");
    process.send(b"\x13");
    process.expect("Save of notes.txt waits for web1");
    process.send(b"and ");
    process.expect("more and one");
    thread::sleep(Duration::from_secs(10).saturating_sub(gone.elapsed()));
    assert_eq!(fs::read(&notes).unwrap(), b"one\n");
    server.come_back();
    process.expect("[Session 1 @ web1] ");
    process.expect("Saved captured revision; newer edits unsaved");
    assert_eq!(fs::read(&notes).unwrap(), b"more one\n");
    process.send(b"\x13");
    process.expect("Saved notes.txt to web1");
    assert_eq!(fs::read(&notes).unwrap(), b"more and one\n");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
    server.wait_until_idle();
    desk.wait_for_ssh();
}

impl Desk {
    /// Start again, connect the session of the server from the Sessions pane, and
    /// show it.
    #[track_caller]
    fn reconnect(&self) -> PtyChild {
        let mut process = self.start(&[]);
        process.expect("New Scratch");
        process.click_label_until("[default]", "[Back]");
        process.expect("not connected");
        connect(&mut process);
        process
    }
}

/// Connect the session of the server from the open Sessions pane, and show it.
#[track_caller]
fn connect(process: &mut PtyChild) {
    process.click_label_until("[Reconnect]", "Reconnected Session 1 @ web1");
    process.expect_absent("not connected");
    process.click_label("  Session 1 @ web1", 1);
    process.send(b"\r");
    process.expect("[Session 1 @ web1] ");
}

/// A file on a server, and an ede that shows it.
#[track_caller]
fn notes_of(server: &Server, desk: &Desk) -> (PathBuf, PtyChild) {
    let notes = server.path("notes.txt");
    fs::write(&notes, "one\n").unwrap();
    server.make_known(&server.path("known"), &server.host());
    let notes = notes.canonicalize().unwrap();
    let mut process = desk.start(&[&format!("ssh://web1{}", notes.display())]);
    process.expect("[Session 1 @ web1]");
    process.expect("1 one");
    process.expect("Opened notes.txt in a new Session on web1");
    (notes, process)
}

/// Quit without the server, and keep the edits.
#[track_caller]
fn keep(mut process: PtyChild) {
    process.send(b"\x11");
    process.expect("web1 is not connected, so this file cannot be saved now.");
    process.expect(">Keep Edits<");
    process.send(b"\r");
    assert!(process.wait().success());
    process.assert_restored();
}

/// Check C17 of quitting: edits that could not be saved come back after the next
/// start, and are saved. When the file has changed meanwhile, only Overwrite puts
/// them there.
#[test]
fn ssh_kept_edits_come_back() {
    let Some(server) = Server::plain() else {
        return;
    };
    let desk = Desk::real(&server);
    let (notes, mut process) = notes_of(&server, &desk);
    server.go();
    process.expect("Connection to web1 lost: ");
    process.send(b"mine ");
    process.expect("1 mine one");
    keep(process);
    desk.wait_for_ssh();
    server.come_back();

    let mut process = desk.reconnect();
    process.expect("1 mine one");
    process.expect("Restored your kept edits to notes.txt");
    process.send(b"\x13");
    process.expect("Saved notes.txt to web1");
    assert_eq!(fs::read(&notes).unwrap(), b"mine one\n");
    server.go();
    process.expect("Connection to web1 lost: ");
    process.send(b"more ");
    process.expect("more ");
    keep(process);
    desk.wait_for_ssh();
    server.come_back();
    fs::write(&notes, "theirs\n").unwrap();

    let mut process = desk.reconnect();
    process.expect("1 more mine one");
    process.expect("The file changed on web1 meanwhile, Save");
    process.send(b"\x13");
    process.expect("notes.txt changed on web1 while your edits were kept.");
    process.expect("On web1 now: 7 bytes, changed 20");
    process.expect(">Keep Editing<");
    // A dialog that comes up by itself takes no keys for half a second.
    let pause = || thread::sleep(Duration::from_millis(700));
    pause();
    process.send(b"\r");
    process.expect_absent("On web1 now");
    assert_eq!(fs::read(&notes).unwrap(), b"theirs\n");
    process.send(b"\x13");
    process.expect(">Keep Editing<");
    pause();
    process.send(b"\x1b[Z");
    process.expect(">Overwrite<");
    assert_eq!(fs::read(&notes).unwrap(), b"theirs\n");
    process.send(b"\r");
    process.expect("Saved notes.txt to web1 over the changed file");
    assert_eq!(fs::read(&notes).unwrap(), b"more mine one\n");
    process.send(b"\x11");
    assert!(process.wait().success());
    process.assert_restored();
    server.wait_until_idle();
    desk.wait_for_ssh();
}

/// How a connection stands when ede ends, and what the user has done.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Standing {
    Clean,
    Unsaved,
    GoneAndUnsaved,
    SaveWaits,
    NotConnected,
}

/// Check C13 of quitting: ede ends in every state of a connection, as usual or
/// killed. No `ssh` is left, the file on the server is whole, the next start
/// connects nothing and removes the working files, and what was kept is there.
#[test]
fn ssh_ede_ends_in_every_state() {
    let Some(server) = Server::plain() else {
        return;
    };
    let desk = Desk::real(&server);
    let (notes, mut process) = notes_of(&server, &desk);
    let stored = || {
        let objects = fs::read_dir(desk.path("state/objects"));
        objects.map_or(0, Iterator::count)
    };
    let mut has_kept = false;
    let states = [
        Standing::Clean,
        Standing::Unsaved,
        Standing::GoneAndUnsaved,
        Standing::SaveWaits,
        Standing::NotConnected,
    ];
    for state in states {
        for is_killed in [true, false] {
            let what = format!("{state:?}, killed: {is_killed}");
            eprintln!("{what}");
            let before = fs::read_to_string(&notes).unwrap();
            let is_edited = !matches!(state, Standing::Clean | Standing::NotConnected);
            if matches!(state, Standing::GoneAndUnsaved | Standing::SaveWaits) {
                server.go();
                process.expect("Connection to web1 lost: ");
            }
            if is_edited {
                process.send(b"new ");
                process.expect("new ");
            }
            if state == Standing::SaveWaits {
                process.send(b"\x13");
                process.expect("Save of notes.txt waits for web1");
            }
            let mut expected = before.clone();
            // What a crash leaves stays in the folder of the ede that ended.
            let is_left = is_killed && is_edited;
            if is_killed {
                if is_left {
                    super::crash::wait_for_next_backup(&desk.path("state"));
                }
                kill(process.editor_pid(), Signal::SIGKILL).unwrap();
                let _ = process.wait();
            } else {
                match state {
                    Standing::Clean | Standing::NotConnected => process.send(b"\x11"),
                    Standing::Unsaved => {
                        process.send(b"\x11");
                        process.expect("Save your changes before continuing?");
                        process.click_label("[Save]", 1);
                        expected = format!("new {before}");
                    }
                    Standing::GoneAndUnsaved | Standing::SaveWaits => {
                        process.send(b"\x11");
                        process.expect(">Keep Edits<");
                        process.send(b"\r");
                        has_kept = true;
                    }
                }
                assert!(process.wait().success(), "{what}");
                process.assert_restored();
            }
            desk.wait_for_ssh();
            server.come_back();
            server.wait_until_idle();
            assert_eq!(fs::read_to_string(&notes).unwrap(), expected, "{what}");
            assert_eq!(stored(), if has_kept { 2 } else { 0 }, "{what}");

            // The next start waits for the user, whatever the server does.
            let logins = server.logins();
            process = desk.start(&[]);
            process.expect("New Scratch");
            process.click_label_until("[default]", "[Back]");
            process.expect("not connected");
            if has_kept || is_left {
                process.expect("1 kept edit");
            }
            let instances = super::instance_folders(&desk.path("state"));
            let count = 1 + usize::from(is_left);
            assert_eq!(instances.len(), count, "{what}: {instances:?}");
            assert_eq!(server.logins(), logins, "{what}");
            let is_next_connected = !matches!(
                (state, is_killed),
                (Standing::SaveWaits, false) | (Standing::NotConnected, _)
            );
            if !is_next_connected {
                process.send(b"\x1b");
                process.expect_absent("[Back]");
                continue;
            }
            connect(&mut process);
            if has_kept || is_left {
                process.expect("Restored your kept edits to notes.txt");
                process.send(b"\x13");
                process.expect("Saved notes.txt to web1");
                has_kept = false;
            } else {
                process.expect("one");
                process.expect_ready();
            }
        }
    }
    process.send(b"\x11");
    assert!(process.wait().success());
}

/// Check C16 of quitting: the profile has the kept text, and nothing has the
/// password that ede remembered until it closed.
#[test]
fn ssh_kept_edits_come_without_a_password() {
    let Some(server) = Server::plain() else {
        return;
    };
    let desk = Desk::real(&server);
    // The server takes the key. The question comes from this script.
    let real = fs::read_to_string(desk.path("bin/ssh")).unwrap();
    let script = real.replacen(
        "exec ",
        &format!(
            "is_login=yes\nfor argument; do case $argument in -G|-V) is_login=;; esac; done\n\
             case $* in *' sh') is_login=;; esac\n\
             [ -z \"$is_login\" ] || \"$SSH_ASKPASS\" \"{}@127.0.0.1's password: \" \
             >>'{}' || exit 255\nexec ",
            user(),
            server.path("answers").display(),
        ),
        1,
    );
    make_program(&desk.path("bin/ssh"), &script);
    let notes = server.path("notes.txt");
    fs::write(&notes, "one\n").unwrap();
    server.make_known(&server.path("known"), &server.host());
    let notes = notes.canonicalize().unwrap();
    let mut process = desk.start(&[&format!("ssh://web1{}", notes.display())]);
    process.expect("SSH: web1 · Password");
    read_the_question();
    process.send(TYPED.as_bytes());
    process.expect(&"*".repeat(TYPED.len()));
    process.send(b"\r");
    process.expect("1 one");
    process.expect("Opened notes.txt in a new Session on web1");
    server.go();
    process.expect("Connection to web1 lost: ");
    process.send(b"mine ");
    process.expect("1 mine one");
    server.come_back();
    // It is given again from memory.
    process.expect("Reconnected to web1 after ");
    server.go();
    process.expect("Connection to web1 lost: ");
    process.send(b"all ");
    process.expect("1 mine all one");
    let answers = fs::read_to_string(server.path("answers")).unwrap();
    assert!(answers.matches(TYPED).count() >= 2, "{answers}");
    keep(process);
    let found = files_with(desk.root.path(), &[TYPED, PASTED]);
    assert_eq!(found, Vec::<PathBuf>::new());
    let texts = fs::read_dir(desk.path("state/objects")).unwrap();
    let mut texts: Vec<_> = texts
        .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect();
    texts.sort();
    assert_eq!(texts, ["mine all one\n", "one\n"]);
}

/// What a question takes with it as it closes by itself: more than a second without a
/// key ends that.
fn pause_after_a_question() {
    thread::sleep(Duration::from_millis(1_200));
}

impl Desk {
    /// From now on a login asks for a password first, when the file `asks` is there. Its
    /// `ssh` notes its process in `login-NAME`, and the answer in `answer-NAME`.
    /// Afterwards it goes on as before: the server itself takes the key.
    fn ask_for_passwords(&self) {
        let real = fs::read_to_string(self.path("bin/ssh")).unwrap();
        let script = real.replacen(
            "exec ",
            &format!(
                "cd '{}'\nis_login=yes\n\
                 for argument; do case $argument in\n\
                 -G|-V) is_login=;;\nweb1|web2) name=$argument;;\nesac; done\n\
                 case $* in *' sh') is_login=;; esac\n\
                 if [ -n \"$is_login\" ] && [ -e asks ]; then\n\
                 echo $$ >new-$name; mv new-$name login-$name\n\
                 while [ -e waits ]; do sleep 0.01; done\n\
                 \"$SSH_ASKPASS\" \"rt@$name's password: \" >answer-$name || exit 255\n\
                 fi\nexec ",
                self.root.path().display(),
            ),
            1,
        );
        make_program(&self.path("bin/ssh"), &script);
    }

    /// The `ssh` that logs in to this target. It is there once the login has begun.
    fn login(&self, name: &str) -> Option<Pid> {
        let pid = fs::read_to_string(self.path(&format!("login-{name}"))).ok()?;
        Some(Pid::from_raw(pid.trim().parse().unwrap()))
    }

    /// What the last `ssh` that logged in to this target got for its question.
    fn answer(&self, name: &str) -> String {
        fs::read_to_string(self.path(&format!("answer-{name}"))).unwrap_or_default()
    }

    /// The `ssh` that logs in to this target ends, whatever it waits for.
    #[track_caller]
    fn end_login(&self, name: &str) {
        kill(self.login(name).unwrap(), Signal::SIGKILL).unwrap();
        fs::remove_file(self.path(&format!("login-{name}"))).unwrap();
    }
}

/// `ssh` ends while its question is open over a text. What the user types or pastes then
/// can be the rest of the password, or all of it. It is not in the text, and in no file.
#[test]
fn ssh_rest_of_a_password_goes_nowhere() {
    let Some(server) = Server::plain() else {
        return;
    };
    let desk = Desk::real(&server);
    desk.ask_for_passwords();
    let (_, mut process) = notes_of(&server, &desk);
    fs::write(desk.path("asks"), "").unwrap();
    server.go();
    process.expect("Connection to web1 lost: ");
    process.expect("(needs you)");
    server.come_back();
    let (begun, rest) = TYPED.split_at(4);
    let pasted = format!("\x1b[200~{PASTED}\x1b[201~\r");
    let mut text = "one".to_owned();
    for (begun, rest) in [(begun, rest), (begun, &pasted), ("", TYPED), ("", &pasted)] {
        process.click_label("[Menu]", 1);
        process.click_label_until("Sessions", "Reconnect to Server");
        process.click_label("Reconnect to Server", 1);
        process.expect("SSH: web1 · Password");
        read_the_question();
        process.send(begun.as_bytes());
        process.expect(&format!("Password  {}", "*".repeat(begun.len())));
        desk.end_login("web1");
        process.expect_absent("SSH: web1 · Password");
        process.send(rest.as_bytes());
        pause_after_a_question();
        // What comes now is for the text again.
        process.send(b"x");
        text.insert(0, 'x');
        process.expect(&format!("1 {text}"));
        process.expect("(needs you)");
    }
    assert_nowhere(&desk, &process, &[&TYPED[4..], PASTED]);
    let _ = kill(process.editor_pid(), Signal::SIGKILL);
}

/// Two servers ask for their passwords at once, over a text of this computer. These are
/// their names, first that of the one whose question is on the screen.
fn two_questions(server: &Server) -> (Desk, PtyChild, [&'static str; 2]) {
    let target = format!(
        "host = \"127.0.0.1\"\nport = {port}\n\n[ssh.targets.options]\n\
         IdentityFile = \"{key}\"\nIdentitiesOnly = \"yes\"\nIdentityAgent = \"none\"\n\
         UserKnownHostsFile = \"{known}\"\n",
        port = server.port(),
        key = server.key(),
        known = server.path("known").display(),
    );
    let two = format!("{target}\n[[ssh.targets]]\nname = \"web2\"\n{target}");
    let desk = Desk::with_real_ssh(&two);
    desk.ask_for_passwords();
    server.make_known(&server.path("known"), &server.host());
    let notes = server.path("notes.txt");
    fs::write(&notes, "one\n").unwrap();
    let notes = notes.canonicalize().unwrap();
    for name in ["web1", "web2"] {
        let mut process = desk.start(&[&format!("ssh://{name}{}", notes.display())]);
        process.expect("1 one");
        process.expect(&format!("Opened notes.txt in a new Session on {name}"));
        process.send(b"\x11");
        assert!(process.wait().success());
    }

    let local = desk.path("local.txt");
    fs::write(&local, "here\n").unwrap();
    let mut process = desk.start(&[&local.display().to_string()]);
    process.expect("1 here");
    // Both logins wait until the user is back in the text.
    fs::write(desk.path("waits"), "").unwrap();
    fs::write(desk.path("asks"), "").unwrap();
    process.click_label_until("[Session 3]", "[Back]");
    for name in ["web1", "web2"] {
        process.expect(&format!("@ {name}"));
        // The first button is that of the first session that does not log in yet.
        process.click_label("[Reconnect]", 1);
        wait_until("no login", || {
            process.drain();
            desk.login(name).is_some()
        });
    }
    process.send(b"\x1b");
    process.expect_absent("[Back]");
    process.click_label("here", 1);
    process.send(b"x");
    process.expect("1 xhere");
    thread::sleep(Duration::from_millis(600));
    fs::remove_file(desk.path("waits")).unwrap();
    process.expect("· Password");
    // Either of them can be the first.
    let screen = process.parser.screen().contents();
    let names = if screen.contains("SSH: web1 · Password") {
        ["web1", "web2"]
    } else {
        ["web2", "web1"]
    };
    read_the_question();
    (desk, process, names)
}

/// The user answers the first of two servers as its `ssh` ends. The other server does not
/// get the rest, and the text does not, when that `ssh` ends right after it.
#[test]
fn ssh_password_for_a_server_is_not_for_the_next() {
    let Some(server) = Server::plain() else {
        return;
    };
    let (desk, mut process, [first, second]) = two_questions(&server);
    let (begun, rest) = TYPED.split_at(4);
    process.send(begun.as_bytes());
    process.expect(&format!("Password  {}", "*".repeat(begun.len())));
    desk.end_login(first);
    process.expect(&format!("SSH: {second} · Password"));
    process.send(rest.as_bytes());
    process.send(format!("\x1b[200~{PASTED}\x1b[201~\r").as_bytes());
    process.expect("Not taken: it was for the question before this one.");
    process.expect(&format!("SSH: {second} · Password"));
    desk.end_login(second);
    process.expect_absent("· Password");
    process.send(format!("{rest}\x1b[200~{PASTED}\x1b[201~\r").as_bytes());
    pause_after_a_question();
    process.send(b"y");
    process.expect("1 xyhere");
    assert_eq!(desk.answer(second), "", "typed for {first}");
    assert_nowhere(&desk, &process, &[rest, PASTED]);
    let _ = kill(process.editor_pid(), Signal::SIGKILL);
}

/// The user looks for the password of the first of two servers in another window, and its
/// `ssh` ends meanwhile. The question of the other server is there as they come back. It
/// does not get what they type at once, and it gets what they type after that.
#[test]
fn ssh_password_typed_on_the_return_is_not_for_the_next() {
    let Some(server) = Server::plain() else {
        return;
    };
    let (desk, mut process, [first, second]) = two_questions(&server);
    process.send(b"\x1b[O");
    desk.end_login(first);
    process.expect(&format!("SSH: {second} · Password"));
    pause_after_a_question();
    process.send(format!("\x1b[I{TYPED}\r").as_bytes());
    process.expect("Not taken: it was for the question before this one.");
    process.expect(&format!("SSH: {second} · Password"));
    assert_eq!(desk.answer(second), "", "typed for {first}");
    pause_after_a_question();
    process.send(b"its own\r");
    process.expect_absent("· Password");
    assert_eq!(desk.answer(second), "its own\n");
    assert_nowhere(&desk, &process, &[TYPED]);
    let _ = kill(process.editor_pid(), Signal::SIGKILL);
}
