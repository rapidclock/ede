//! The macOS pasteboard helper (`ede --ede-pasteboard-write` and
//! `--ede-pasteboard-read`) against the system pasteboard, checked with
//! `pbcopy` and `pbpaste`.
//!
//! The test replaces the contents of the general pasteboard, so it is
//! ignored by default. CI runs it on its macOS runner; run it locally only
//! when losing the current clipboard does not matter:
//! `cargo test --test macos_pasteboard -- --ignored`.
#![cfg(target_os = "macos")]

use std::{
    io::Write,
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Command, Output, Stdio},
};

/// Run the helper with `stdin`, returning its exit code and output.
fn helper(mode: &str, stdin: Stdio) -> (Option<i32>, Vec<u8>) {
    let Output { status, stdout, .. } = Command::new(env!("CARGO_BIN_EXE_ede"))
        .arg(mode)
        .stdin(stdin)
        .stderr(Stdio::inherit())
        .output()
        .unwrap();
    (status.code(), stdout)
}

/// Write `bytes` through the helper from a private regular file, as ede does.
fn write(bytes: &[u8]) -> Option<i32> {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(bytes).unwrap();
    helper("--ede-pasteboard-write", Stdio::from(file)).0
}

/// A system pasteboard tool in a UTF-8 locale. `pbcopy` and `pbpaste`
/// convert text through the locale's encoding, so under the C locale of a
/// bare CI shell non-ASCII text would not round-trip.
fn tool(name: &str) -> Command {
    let mut command = Command::new(name);
    command
        .env("LANG", "en_US.UTF-8")
        .env("LC_ALL", "en_US.UTF-8");
    command
}

fn pbpaste() -> Vec<u8> {
    let output = tool("pbpaste").args(["-Prefer", "txt"]).output().unwrap();
    assert!(output.status.success());
    output.stdout
}

fn pbcopy(bytes: &[u8]) {
    let mut child = tool("pbcopy").stdin(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(bytes).unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
#[ignore = "replaces the system pasteboard; run on CI or deliberately"]
fn pasteboard_helper_round_trips_with_the_system_tools() {
    // Unicode, CRLF and a size well past any pipe buffer, unchanged both ways.
    let mut text = "naïve ✓ 日本語 🎉\r\nsecond line\r\n"
        .repeat(16)
        .into_bytes();
    text.extend(b"x".repeat(3 << 20));
    assert_eq!(write(&text), Some(0));
    assert_eq!(pbpaste(), text);

    let copied = "from pbcopy: ünïcödé\r\nend".as_bytes();
    pbcopy(copied);
    let (code, read) = helper("--ede-pasteboard-read", Stdio::null());
    assert_eq!(code, Some(0));
    assert_eq!(read, copied);

    // The writer takes only a non-empty regular file, and leaves the
    // pasteboard alone otherwise. The pipe holds bytes, so its size is not
    // zero on macOS and its file type is what refuses it. A socket's type
    // bits include all of a regular file's.
    assert_eq!(write(b""), Some(1));
    let (reader, mut writer) = std::io::pipe().unwrap();
    writer.write_all(b"from a pipe").unwrap();
    let (code, _) = helper("--ede-pasteboard-write", Stdio::from(OwnedFd::from(reader)));
    assert_eq!(code, Some(1));
    let (socket, mut peer) = UnixStream::pair().unwrap();
    peer.write_all(b"from a socket").unwrap();
    let (code, _) = helper("--ede-pasteboard-write", Stdio::from(OwnedFd::from(socket)));
    assert_eq!(code, Some(1));
    drop((writer, peer));
    assert_eq!(pbpaste(), copied);

    // A pasteboard holding no plain text reads as exit 3.
    let image_only = Command::new("osascript")
        .args([
            "-l",
            "JavaScript",
            "-e",
            "ObjC.import('AppKit'); const board = $.NSPasteboard.generalPasteboard; \
             board.clearContents; \
             board.setDataForType($.NSData.alloc.init, 'public.png');",
        ])
        .status()
        .unwrap();
    assert!(image_only.success());
    let (code, read) = helper("--ede-pasteboard-read", Stdio::null());
    assert_eq!(code, Some(3), "read {:?}", String::from_utf8_lossy(&read));
}
