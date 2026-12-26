//! Process-level CLI checks require neither a terminal nor terminal escape parsing.

use nix::unistd::{pipe, write};
use std::{
    io::Read,
    os::fd::OwnedFd,
    process::{Command, Stdio},
};

/// Run the compiled binary with redirected streams.
fn command() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ede"));
    command.stdin(Stdio::null()).env("TERM", "xterm-256color");
    command
}

/// Every diagnostic/informational path must remain plain text when redirected.
fn assert_plain(bytes: &[u8]) {
    assert!(
        !bytes.contains(&0x1b),
        "unexpected escape sequence: {bytes:?}"
    );
}

/// Check C10 of logging in: `ssh` starts ede with two variables and with one
/// argument, its question. With anything else ede starts as usual.
#[test]
fn a_question_of_ssh_needs_both_variables_and_one_argument() {
    let (socket, token) = (("EDE_SSH_ASK", "/nowhere"), ("EDE_SSH_ASK_TOKEN", "0"));
    for variable in [socket, token] {
        let output = command().envs([variable]).arg("-V").output().unwrap();
        assert!(output.status.success(), "{variable:?}");
        assert!(String::from_utf8_lossy(&output.stdout).starts_with("ede "));
    }
    let usual = command().args(["--help", "extra"]).output().unwrap();
    let both = [socket, token];
    let output = command()
        .envs(both)
        .args(["--help", "extra"])
        .output()
        .unwrap();
    assert_eq!(output, usual);
    // This is a question, but nobody is there to answer it.
    let output = command().envs(both).arg("-V").output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty() && output.stderr.is_empty());
}

/// Help/version precede terminal validation, while unrecognized arguments use exit code two.
#[test]
fn informational_flags_and_argument_errors() {
    for flag in ["--help", "-h", "--version", "-V"] {
        let output = command().arg(flag).env_remove("TERM").output().unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains(env!("CARGO_PKG_VERSION")));
        assert!(output.stderr.is_empty());
        assert_plain(&output.stdout);
        if matches!(flag, "--help" | "-h") {
            let help = String::from_utf8(output.stdout).unwrap();
            assert!(help.contains("--follow FILE"));
            assert!(help.contains("producer | ede"));
            assert!(help.contains("--safe-config"));
            assert!(help.contains("[--] DIR"));
        }
    }
    for args in [
        vec!["--unknown"],
        vec!["--help", "extra"],
        vec!["--follow"],
        vec!["--follow", "first", "second"],
        vec!["first", "--follow", "second"],
        vec!["file", "--safe-config"],
        vec!["--safe-config", "--safe-config"],
        vec!["--safe-config", "--help"],
        vec!["--safe-config", "--follow"],
        vec!["--safe-config", "--follow", "first", "second"],
    ] {
        let output = command().args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert_plain(&output.stderr);
    }
}

/// A folder argument must stand alone: no files, second folder, pipe or
/// `--follow`. Each mistake is a usage error before any session is created.
#[test]
fn folder_arguments_must_stand_alone() {
    let fixture = tempfile::tempdir().unwrap();
    let state = fixture.path().join("state");
    let folder = fixture.path().join("folder");
    let other = fixture.path().join("other");
    let file = fixture.path().join("file.txt");
    std::fs::create_dir(&folder).unwrap();
    std::fs::create_dir(&other).unwrap();
    std::fs::write(&file, "text").unwrap();
    let [folder, other, file] = [&folder, &other, &file].map(|path| path.to_str().unwrap());
    for (args, message) in [
        (vec![folder, file], "together with files"),
        (vec![file, folder], "together with files"),
        (vec![folder, other], "one folder at a time"),
        (vec!["--follow", folder], "--follow"),
        (vec![folder], "piped input"),
    ] {
        let (read, write_end) = pipe().unwrap();
        write(&write_end, b"retain me").unwrap();
        drop(write_end);
        let output = command()
            .args(&args)
            .env("EDE_STATE_DIR", &state)
            .stdin(Stdio::from(read.try_clone().unwrap()))
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(stderr.contains(message), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty());
        assert_plain(&output.stderr);
        let mut retained = String::new();
        std::fs::File::from(read)
            .read_to_string(&mut retained)
            .unwrap();
        assert_eq!(retained, "retain me");
        assert!(!state.exists(), "{args:?} touched the profile");
    }
}

/// Standard input that is piped cannot be combined with direct following.
#[test]
fn incompatible_stream_startup_leaves_input_unread() {
    for args in [
        vec!["--follow", "file"],
        vec!["--safe-config", "--follow", "file"],
    ] {
        let (code, stderr) = run_with_unread_pipe(&args);
        assert_eq!(code, Some(2), "{stderr}");
    }
}

/// Any number of files can be named, with a pipe or without: ede stops later,
/// at the redirected standard output.
#[test]
fn thousands_of_file_arguments_are_accepted() {
    for count in [149, 150, 5_000] {
        let (code, stderr) = run_with_unread_pipe(&vec!["file"; count]);
        assert_eq!(code, Some(1), "{count} files: {stderr}");
        assert!(stderr.contains("requires terminal"), "{stderr}");
    }
}

/// A path that starts with a dash needs `--` before it, and the message says so.
#[test]
fn dash_prefixed_paths_need_a_separator() {
    let (code, stderr) = run_with_unread_pipe(&["file", "-other"]);
    assert_eq!(code, Some(2));
    assert_eq!(stderr, "ede: use -- before dash-prefixed paths\n");
    let (code, stderr) = run_with_unread_pipe(&["--", "file", "-other"]);
    assert_eq!(code, Some(1), "{stderr}");
}

/// Run ede with `args` and a pipe that has text in it, and check that it reads
/// none of it and prints nothing but plain diagnostics. Returns its exit code
/// and those.
fn run_with_unread_pipe(args: &[&str]) -> (Option<i32>, String) {
    let (read, write_end) = pipe().unwrap();
    write(&write_end, b"retain me").unwrap();
    drop(write_end);
    let output = command()
        .args(args)
        .stdin(Stdio::from(read.try_clone().unwrap()))
        .output()
        .unwrap();
    assert!(output.stdout.is_empty());
    assert_plain(&output.stderr);
    let mut retained = String::new();
    std::fs::File::from(read)
        .read_to_string(&mut retained)
        .unwrap();
    assert_eq!(retained, "retain me");
    let stderr = String::from_utf8_lossy(&output.stderr);
    (output.status.code(), stderr.into_owned())
}

/// Reject a pipe before consuming any bytes; retain a duplicate reader to prove this.
#[test]
fn non_tty_input_is_not_consumed() {
    let (read, write_end) = pipe().unwrap();
    write(&write_end, b"retained pipe data").unwrap();
    drop(write_end);
    let duplicate: OwnedFd = read.try_clone().unwrap();
    let output = command().stdin(Stdio::from(duplicate)).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_plain(&output.stderr);
    let mut retained = String::new();
    std::fs::File::from(read)
        .read_to_string(&mut retained)
        .unwrap();
    assert_eq!(retained, "retained pipe data");
}

/// A tty for stdout alone does not give the child a controlling terminal.
#[test]
fn stdout_pty_without_controlling_terminal_leaves_pipe_and_modes_intact() {
    use std::os::unix::process::CommandExt;

    let pty = nix::pty::openpty(None, None).unwrap();
    let original = nix::sys::termios::tcgetattr(&pty.slave).unwrap();
    let (reader, writer) = pipe().unwrap();
    write(&writer, b"must stay unread").unwrap();
    drop(writer);
    let mut child = command();
    child
        .stdin(Stdio::from(reader.try_clone().unwrap()))
        .stdout(Stdio::from(pty.slave.try_clone().unwrap()));
    // SAFETY: setsid is async-signal-safe; the pre-exec hook uses no inherited locks.
    unsafe {
        child.pre_exec(|| nix::unistd::setsid().map(|_| ()).map_err(Into::into));
    }
    let output = child.output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("controlling terminal"));
    assert_plain(&output.stderr);
    assert_eq!(nix::sys::termios::tcgetattr(&pty.slave).unwrap(), original);
    let flags = nix::fcntl::OFlag::O_NONBLOCK;
    nix::fcntl::fcntl(&pty.master, nix::fcntl::FcntlArg::F_SETFL(flags)).unwrap();
    assert_eq!(
        nix::unistd::read(&pty.master, &mut [0; 1]),
        Err(nix::errno::Errno::EAGAIN)
    );
    let mut retained = String::new();
    std::fs::File::from(reader)
        .read_to_string(&mut retained)
        .unwrap();
    assert_eq!(retained, "must stay unread");
}

/// TTY stdin alone is insufficient: redirected stdout must receive no escape sequences.
#[test]
fn redirected_stdout_fails_before_terminal_mutation() {
    let pty = nix::pty::openpty(None, None).unwrap();
    let original = nix::sys::termios::tcgetattr(&pty.slave).unwrap();
    let output = command()
        .stdin(Stdio::from(pty.slave.try_clone().unwrap()))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert_plain(&output.stderr);
    assert_eq!(nix::sys::termios::tcgetattr(&pty.slave).unwrap(), original);
}

/// Native paths and -- are accepted before terminal validation.
#[test]
fn file_paths_are_accepted_without_consuming_redirected_input() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};
    for args in [
        vec![OsString::from("file.txt")],
        vec!["file.txt".into(), "another.txt".into()],
        vec!["--".into(), "--help".into()],
        vec!["--".into(), "-first".into(), "-second".into()],
        vec![OsString::from_vec(b"source-\xff".to_vec())],
        vec!["--".into()],
        vec!["--safe-config".into()],
        vec!["--safe-config".into(), "file.txt".into()],
        vec!["--safe-config".into(), "--".into(), "-first".into()],
        vec!["--safe-config".into(), "--".into(), "--safe-config".into()],
    ] {
        let output = command().args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("requires terminal"));
        assert_plain(&output.stderr);
    }
}
