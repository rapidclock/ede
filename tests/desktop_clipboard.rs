//! Real X11 selection protocol checks in an isolated Xvfb server.

#![cfg(target_os = "linux")]

mod support;

use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    os::fd::AsFd,
    process::{Child, Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use x11rb::{
    COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE,
    connection::Connection,
    protocol::{Event, xproto::*},
    rust_connection::{DefaultStream, RustConnection},
    wrapper::ConnectionExt as _,
};
use x11rb_protocol::parse_display::ConnectAddress;

/// The X authorization protocol Xvfb checks a cookie with.
const COOKIE_PROTOCOL: &[u8] = b"MIT-MAGIC-COOKIE-1";

struct Process(Child);

impl Process {
    fn finish(&mut self) -> ExitStatus {
        let deadline = support::deadline();
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "clipboard process did not exit");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A temporary display with clipboard traffic isolated from the real desktop.
struct Display {
    server: Process,
    name: String,
    number: u32,
    /// The cookie the server requires, and the authority file holding it.
    cookie: Option<([u8; 16], tempfile::NamedTempFile)>,
}

impl Display {
    /// A display that admits local clients without a cookie.
    fn open() -> Self {
        Self::start(None)
    }

    /// A display that admits only clients presenting a fresh cookie.
    fn open_with_cookie() -> Self {
        let mut cookie = [0; 16];
        File::open("/dev/urandom")
            .unwrap()
            .read_exact(&mut cookie)
            .unwrap();
        let mut authority = tempfile::NamedTempFile::new().unwrap();
        authority.write_all(&wild_authority(&cookie)).unwrap();
        authority.flush().unwrap();
        Self::start(Some((cookie, authority)))
    }

    fn start(cookie: Option<([u8; 16], tempfile::NamedTempFile)>) -> Self {
        let mut command = Command::new("Xvfb");
        command.args([
            "-displayfd",
            "1",
            "-screen",
            "0",
            "800x600x24",
            "-nolisten",
            "tcp",
            // Without this the server resets whenever its last client leaves,
            // and a connection made during the reset fails.
            "-noreset",
        ]);
        if let Some((_, authority)) = &cookie {
            command.arg("-auth").arg(authority.path());
        }
        let mut server = Process(
            command
                .stdout(Stdio::piped())
                .spawn()
                .expect("Xvfb is required for this test"),
        );
        let pipe = server.0.stdout.take().unwrap();
        let (send, receive) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut line = String::new();
            BufReader::new(pipe).read_line(&mut line).unwrap();
            send.send(line.trim().parse::<u32>().unwrap()).unwrap();
        });
        let number = receive.recv_timeout(support::timeout()).unwrap();
        Self {
            server,
            name: format!(":{number}"),
            number,
            cookie,
        }
    }

    /// An ede clipboard helper for this display, given its cookie if any.
    fn helper(&self, mode: &str) -> Command {
        let mut helper = Command::new(env!("CARGO_BIN_EXE_ede"));
        helper
            .arg(mode)
            .env("DISPLAY", &self.name)
            .env_remove("XAUTHORITY")
            .env("EDE_X11_PEER", self.server.0.id().to_string());
        if let Some((_, authority)) = &self.cookie {
            helper.env("XAUTHORITY", authority.path());
        }
        helper
    }

    fn copy(&self, bytes: &[u8]) -> Process {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(bytes).unwrap();
        self.copy_from_file(file)
    }

    fn copy_from_file(&self, file: File) -> Process {
        // The helper serves by offset, independently of the writer's file cursor.
        let mut owner = Process(
            self.helper("--ede-x11-clipboard-write")
                .stdin(file)
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let mut pipe = owner.0.stdout.take().unwrap();
        let (send, receive) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut ack = [0];
            let valid = pipe.read_exact(&mut ack).is_ok() && ack == [1];
            send.send(valid).unwrap();
        });
        assert!(
            receive.recv_timeout(support::timeout()).unwrap(),
            "no ownership acknowledgement"
        );
        owner
    }

    fn paste(&self, expected_peer: bool) -> (ExitStatus, Vec<u8>) {
        let mut command = self.helper("--ede-x11-clipboard-read");
        if !expected_peer {
            command.env("EDE_X11_PEER", "0");
        }
        run(&mut command)
    }
}

/// Run `command` to completion, collecting its stdout.
fn run(command: &mut Command) -> (ExitStatus, Vec<u8>) {
    let mut process = Process(command.stdout(Stdio::piped()).spawn().unwrap());
    let mut pipe = process.0.stdout.take().unwrap();
    let drain = thread::spawn(move || {
        let mut output = Vec::new();
        pipe.read_to_end(&mut output).unwrap();
        output
    });
    let status = process.finish();
    (status, drain.join().unwrap())
}

/// An X authority file with one cookie for any local display.
fn wild_authority(cookie: &[u8]) -> Vec<u8> {
    let mut entry = 0xffff_u16.to_be_bytes().to_vec();
    for field in [&b""[..], b"", COOKIE_PROTOCOL, cookie] {
        entry.extend_from_slice(&u16::try_from(field.len()).unwrap().to_be_bytes());
        entry.extend_from_slice(field);
    }
    entry
}

/// Text that reveals a misplaced or repeated slice.
fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| b'a' + (index % 23) as u8 + (index / 4099 % 3) as u8)
        .collect()
}

/// A third-party X client, standing in for another desktop application.
struct Client {
    connection: RustConnection,
    root: Window,
    window: Window,
    clipboard: Atom,
}

impl Client {
    fn connect(display: &Display) -> Self {
        let path = format!("/tmp/.X11-unix/X{}", display.number);
        let (stream, _) = DefaultStream::connect(&ConnectAddress::Socket(path)).unwrap();
        let (name, data) = display
            .cookie
            .as_ref()
            .map(|(cookie, _)| (COOKIE_PROTOCOL.to_vec(), cookie.to_vec()))
            .unwrap_or_default();
        let connection =
            RustConnection::connect_to_stream_with_auth_info(stream, 0, name, data).unwrap();
        let root = connection.setup().roots[0].root;
        let clipboard = intern(&connection, "CLIPBOARD");
        let mut client = Self {
            connection,
            root,
            window: NONE,
            clipboard,
        };
        client.window = client.new_window();
        client
    }

    /// An unmapped window that reports its property changes.
    fn new_window(&self) -> Window {
        let window = self.connection.generate_id().unwrap();
        self.connection
            .create_window(
                COPY_DEPTH_FROM_PARENT,
                window,
                self.root,
                0,
                0,
                1,
                1,
                0,
                WindowClass::INPUT_OUTPUT,
                COPY_FROM_PARENT,
                &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )
            .unwrap()
            .check()
            .unwrap();
        window
    }

    fn destroy(&self, window: Window) {
        self.connection
            .destroy_window(window)
            .unwrap()
            .check()
            .unwrap();
    }

    fn atom(&self, name: &str) -> Atom {
        intern(&self.connection, name)
    }

    fn name(&self, atom: Atom) -> String {
        let reply = self
            .connection
            .get_atom_name(atom)
            .unwrap()
            .reply()
            .unwrap();
        String::from_utf8(reply.name).unwrap()
    }

    /// The first event `pick` accepts; earlier events are discarded.
    fn until<T>(&self, mut pick: impl FnMut(Event) -> Option<T>) -> T {
        let deadline = support::deadline();
        loop {
            if let Some(event) = self.connection.poll_for_event().unwrap() {
                if let Some(found) = pick(event) {
                    return found;
                }
                continue;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "the expected X event never arrived");
            let mut socket = [PollFd::new(
                self.connection.stream().as_fd(),
                PollFlags::POLLIN,
            )];
            let wait = PollTimeout::from(left.as_millis().min(1000) as u16);
            match poll(&mut socket, wait) {
                Ok(_) | Err(nix::errno::Errno::EINTR) => {}
                Err(error) => panic!("poll failed: {error}"),
            }
        }
    }

    /// Ask the CLIPBOARD owner for `target` and return the property it reported.
    fn convert(&self, window: Window, target: Atom, property: Atom, time: Timestamp) -> Atom {
        self.connection
            .convert_selection(window, self.clipboard, target, property, time)
            .unwrap()
            .check()
            .unwrap();
        self.until(|event| match event {
            Event::SelectionNotify(notify)
                if notify.requestor == window && notify.target == target =>
            {
                Some(notify.property)
            }
            _ => None,
        })
    }

    /// Read a whole property, deleting it as an ICCCM requestor does.
    fn take(&self, window: Window, property: Atom) -> GetPropertyReply {
        self.connection
            .get_property(true, window, property, AtomEnum::ANY, 0, u32::MAX)
            .unwrap()
            .reply()
            .unwrap()
    }

    /// Receive an INCR transfer whose INCR property is still unread.
    fn receive_incr(&self, window: Window, property: Atom) -> Vec<u8> {
        assert_eq!(self.take(window, property).type_, self.atom("INCR"));
        let mut received = Vec::new();
        loop {
            self.until(|event| match event {
                Event::PropertyNotify(change)
                    if change.window == window
                        && change.atom == property
                        && change.state == Property::NEW_VALUE =>
                {
                    Some(())
                }
                _ => None,
            });
            let chunk = self.take(window, property);
            if chunk.value.is_empty() {
                return received;
            }
            assert_eq!(chunk.format, 8);
            received.extend_from_slice(&chunk.value);
        }
    }

    /// Report `property` (or `NONE`) for `request` to its requestor.
    fn notify(&self, request: &SelectionRequestEvent, property: Atom) {
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property,
        };
        self.connection
            .send_event(false, request.requestor, EventMask::NO_EVENT, notify)
            .unwrap()
            .check()
            .unwrap();
    }

    /// Answer `request` with text of type `kind` stored in one property.
    fn answer(&self, request: &SelectionRequestEvent, kind: &str, text: &[u8]) {
        self.connection
            .change_property8(
                PropMode::REPLACE,
                request.requestor,
                request.property,
                self.atom(kind),
                text,
            )
            .unwrap()
            .check()
            .unwrap();
        self.notify(request, request.property);
    }

    /// Answer `request` incrementally, declaring `declared` bytes and sending `text`.
    fn answer_incr(&self, request: &SelectionRequestEvent, declared: u32, text: &[u8]) {
        let (window, property) = (request.requestor, request.property);
        self.connection
            .change_window_attributes(
                window,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )
            .unwrap()
            .check()
            .unwrap();
        self.connection
            .change_property32(
                PropMode::REPLACE,
                window,
                property,
                self.atom("INCR"),
                &[declared],
            )
            .unwrap()
            .check()
            .unwrap();
        self.notify(request, property);
        let utf8 = self.atom("UTF8_STRING");
        for chunk in text.chunks(48 << 10).chain([&[][..]]) {
            self.until(|event| match event {
                Event::PropertyNotify(change)
                    if change.window == window
                        && change.atom == property
                        && change.state == Property::DELETE =>
                {
                    Some(())
                }
                _ => None,
            });
            self.connection
                .change_property8(PropMode::REPLACE, window, property, utf8, chunk)
                .unwrap()
                .check()
                .unwrap();
        }
    }
}

fn intern(connection: &RustConnection, name: &str) -> Atom {
    connection
        .intern_atom(false, name.as_bytes())
        .unwrap()
        .reply()
        .unwrap()
        .atom
}

/// Take CLIPBOARD as a third-party owner that handles `requests` requests
/// with `answer`, and return the targets that were requested.
fn foreign_owner(
    display: &Display,
    requests: usize,
    answer: impl Fn(&Client, &SelectionRequestEvent) + Send + 'static,
) -> thread::JoinHandle<Vec<String>> {
    let client = Client::connect(display);
    client
        .connection
        .set_selection_owner(client.window, client.clipboard, CURRENT_TIME)
        .unwrap()
        .check()
        .unwrap();
    let owner = client
        .connection
        .get_selection_owner(client.clipboard)
        .unwrap()
        .reply()
        .unwrap()
        .owner;
    assert_eq!(owner, client.window);
    thread::spawn(move || {
        (0..requests)
            .map(|_| {
                let request = client.until(|event| match event {
                    Event::SelectionRequest(request) => Some(request),
                    _ => None,
                });
                answer(&client, &request);
                client.name(request.target)
            })
            .collect()
    })
}

/// Cover ownership acknowledgement, small and incremental transfers, repeated reads and replacement.
#[test]
#[ignore = "requires Xvfb; run explicitly against an isolated local display"]
fn x11_clipboard_round_trip_and_owner_replacement() {
    let display = Display::open();
    let (status, bytes) = display.paste(true);
    assert_eq!(status.code(), Some(3));
    assert!(bytes.is_empty());

    let marker = "local 界\r\ntext\n".as_bytes();
    let mut small = display.copy(marker);
    assert_eq!(display.paste(true).1, marker);
    let (status, bytes) = display.paste(false);
    assert_eq!(status.code(), Some(1));
    assert!(bytes.is_empty());

    let large = marker.repeat((3 << 20) / marker.len() + 1);
    let mut owner = display.copy(&large);
    assert!(small.finish().success());
    for _ in 0..2 {
        let (status, bytes) = display.paste(true);
        assert!(status.success());
        assert_eq!(bytes, large);
    }
    let replacement = "different 界\nclipboard".as_bytes();
    let _new = display.copy(replacement);
    assert!(owner.finish().success());
    assert_eq!(display.paste(true).1, replacement);
}

/// The ede owner answers TARGETS, TIMESTAMP and every advertised text target,
/// honours the obsolete `None` property, and refuses other targets and
/// requests older than its ownership.
#[test]
#[ignore = "requires Xvfb; run explicitly against an isolated local display"]
fn x11_owner_answers_each_advertised_target_to_other_clients() {
    let display = Display::open();
    let text = "owner 界\n".as_bytes();
    let _owner = display.copy(text);
    let client = Client::connect(&display);
    let (window, property) = (client.window, client.atom("EDE_TEST_PROPERTY"));

    let targets = client.atom("TARGETS");
    assert_eq!(
        client.convert(window, targets, property, CURRENT_TIME),
        property
    );
    let reply = client.take(window, property);
    assert_eq!((reply.type_, reply.format), (AtomEnum::ATOM.into(), 32));
    let names: Vec<String> = reply
        .value32()
        .unwrap()
        .map(|atom| client.name(atom))
        .collect();
    assert_eq!(
        names,
        [
            "TARGETS",
            "TIMESTAMP",
            "TEXT",
            "UTF8_STRING",
            "text/plain;charset=utf-8",
            "text/plain"
        ]
    );

    let timestamp = client.atom("TIMESTAMP");
    assert_eq!(
        client.convert(window, timestamp, property, CURRENT_TIME),
        property
    );
    let reply = client.take(window, property);
    assert_eq!((reply.type_, reply.format), (AtomEnum::INTEGER.into(), 32));
    let owned_since: Vec<u32> = reply.value32().unwrap().collect();
    assert_eq!(owned_since.len(), 1);
    let owned_since = owned_since[0];

    for (target, kind) in [
        ("TEXT", "UTF8_STRING"),
        ("UTF8_STRING", "UTF8_STRING"),
        ("text/plain;charset=utf-8", "text/plain;charset=utf-8"),
        ("text/plain", "text/plain"),
    ] {
        let target = client.atom(target);
        assert_eq!(
            client.convert(window, target, property, CURRENT_TIME),
            property
        );
        let reply = client.take(window, property);
        assert_eq!(client.name(reply.type_), kind);
        assert_eq!((reply.format, reply.value.as_slice()), (8, text));
    }

    // An obsolete client names no property: the target names it instead.
    let utf8 = client.atom("UTF8_STRING");
    assert_eq!(client.convert(window, utf8, NONE, CURRENT_TIME), utf8);
    assert_eq!(client.take(window, utf8).value, text);

    for target in ["STRING", "COMPOUND_TEXT", "image/png", "MULTIPLE"] {
        let target = client.atom(target);
        assert_eq!(
            client.convert(window, target, property, CURRENT_TIME),
            NONE,
            "{}",
            client.name(target)
        );
        assert_eq!(client.take(window, property).type_, NONE);
    }

    assert_eq!(
        client.convert(window, utf8, property, owned_since.wrapping_sub(1)),
        NONE,
        "a request from before the copy is refused"
    );
    assert_eq!(
        client.convert(window, utf8, property, owned_since),
        property
    );
    assert_eq!(client.take(window, property).value, text);
}

/// At most eight incremental transfers run at once; a duplicate request is
/// refused; a requestor destroyed mid-transfer releases its slot; and the
/// owner exits once replaced and its transfers are gone.
#[test]
#[ignore = "requires Xvfb; run explicitly against an isolated local display"]
fn x11_owner_bounds_incremental_transfers_and_releases_destroyed_requestors() {
    let display = Display::open();
    let large = pattern(300 << 10);
    let mut owner = display.copy(&large);
    let client = Client::connect(&display);
    let (utf8, incr, property) = (
        client.atom("UTF8_STRING"),
        client.atom("INCR"),
        client.atom("EDE_TEST_PROPERTY"),
    );
    let windows: Vec<Window> = (0..10).map(|_| client.new_window()).collect();
    let start = |window| client.convert(window, utf8, property, CURRENT_TIME);
    let pending = |window| {
        client
            .connection
            .get_property(false, window, property, AtomEnum::ANY, 0, 1)
            .unwrap()
            .reply()
            .unwrap()
            .type_
    };
    for &window in &windows[..8] {
        assert_eq!(start(window), property);
        assert_eq!(pending(window), incr);
    }
    assert_eq!(start(windows[8]), NONE, "a ninth transfer is refused");

    // Take one slice of the third transfer, then close its requestor.
    let mid = windows[2];
    assert_eq!(client.take(mid, property).type_, incr);
    client.until(|event| match event {
        Event::PropertyNotify(change)
            if change.window == mid
                && change.atom == property
                && change.state == Property::NEW_VALUE =>
        {
            Some(())
        }
        _ => None,
    });
    let slice = client.take(mid, property).value;
    assert!(!slice.is_empty() && slice.len() < large.len());
    assert_eq!(slice, large[..slice.len()]);
    client.destroy(mid);

    assert_eq!(start(windows[0]), NONE, "a duplicate request is refused");
    assert_eq!(
        start(windows[8]),
        property,
        "the closed requestor's slot is free"
    );
    assert_eq!(start(windows[9]), NONE, "the limit holds again");
    assert_eq!(client.receive_incr(windows[8], property), large);
    assert_eq!(
        start(windows[9]),
        property,
        "a finished transfer frees its slot"
    );

    client
        .connection
        .set_selection_owner(client.window, client.clipboard, CURRENT_TIME)
        .unwrap()
        .check()
        .unwrap();
    for (index, &window) in windows.iter().enumerate() {
        if index != 2 {
            client.destroy(window);
        }
    }
    assert!(owner.finish().success());
}

/// The reader asks for each text target in order and accepts only 8-bit
/// UTF-8 text in the property it named, whole or incremental.
#[test]
#[ignore = "requires Xvfb; run explicitly against an isolated local display"]
fn x11_reader_accepts_only_utf8_text_from_other_owners() {
    let display = Display::open();
    let all_targets = ["UTF8_STRING", "text/plain;charset=utf-8", "text/plain"];
    let check = |requests, answer: fn(&Client, &SelectionRequestEvent)| {
        let owner = foreign_owner(&display, requests, answer);
        let pasted = display.paste(true);
        (pasted.0.code(), pasted.1, owner.join().unwrap())
    };

    // A STRING-only owner refuses every UTF-8 target: no plain text.
    let (code, bytes, asked) = check(3, |client, request| client.notify(request, NONE));
    assert_eq!((code, bytes.as_slice()), (Some(3), &b""[..]));
    assert_eq!(asked, all_targets);

    let (code, bytes, asked) = check(3, |client, request| {
        if client.name(request.target) == "text/plain" {
            client.answer(request, "text/plain", "plain 界".as_bytes());
        } else {
            client.notify(request, NONE);
        }
    });
    assert_eq!((code, bytes.as_slice()), (Some(0), "plain 界".as_bytes()));
    assert_eq!(asked, all_targets);

    // One property far larger than a single read.
    let (code, bytes, _) = check(1, |client, request| {
        client.answer(request, "UTF8_STRING", &pattern((1 << 20) + 3));
    });
    assert_eq!(code, Some(0));
    assert!(bytes == pattern((1 << 20) + 3), "large property mangled");

    let (code, bytes, _) = check(1, |client, request| {
        client.answer_incr(request, 200 << 10, &pattern(200 << 10));
    });
    assert_eq!(code, Some(0));
    assert!(bytes == pattern(200 << 10), "incremental transfer mangled");

    for (case, answer) in [
        (
            "an incremental transfer ending early",
            (|client, request| client.answer_incr(request, 100 << 10, &pattern(10 << 10)))
                as fn(&Client, &SelectionRequestEvent),
        ),
        ("STRING for UTF8_STRING", |client, request| {
            client.answer(request, "STRING", b"latin")
        }),
        ("16-bit text", |client, request| {
            client
                .connection
                .change_property16(
                    PropMode::REPLACE,
                    request.requestor,
                    request.property,
                    request.target,
                    &[0x4142],
                )
                .unwrap()
                .check()
                .unwrap();
            client.notify(request, request.property);
        }),
        ("another property", |client, request| {
            // Valid text waits in the requested property too: only the
            // reported property may be read.
            let other = client.atom("EDE_OTHER_PROPERTY");
            for property in [request.property, other] {
                client
                    .connection
                    .change_property8(
                        PropMode::REPLACE,
                        request.requestor,
                        property,
                        request.target,
                        b"stray",
                    )
                    .unwrap()
                    .check()
                    .unwrap();
            }
            client.notify(request, other);
        }),
    ] {
        let (code, _, asked) = check(1, answer);
        assert_eq!(code, Some(1), "{case}");
        assert_eq!(asked, ["UTF8_STRING"], "{case}");
    }
}

/// The owner serves only a nonempty regular file; it never acknowledges an
/// empty file, a directory or a pipe.
#[test]
#[ignore = "requires Xvfb; run explicitly against an isolated local display"]
fn x11_writer_refuses_empty_or_unseekable_input() {
    let display = Display::open();
    let directory = tempfile::tempdir().unwrap();
    for input in [
        tempfile::tempfile().unwrap(),
        File::open(directory.path()).unwrap(),
    ] {
        let (status, ack) = run(display.helper("--ede-x11-clipboard-write").stdin(input));
        assert_eq!((status.code(), ack.as_slice()), (Some(1), &b""[..]));
    }

    let (read, mut write) = std::io::pipe().unwrap();
    write.write_all(b"piped text").unwrap();
    drop(write);
    let (status, ack) = run(display.helper("--ede-x11-clipboard-write").stdin(read));
    assert_eq!((status.code(), ack.as_slice()), (Some(1), &b""[..]));

    let client = Client::connect(&display);
    let owner = client
        .connection
        .get_selection_owner(client.clipboard)
        .unwrap()
        .reply()
        .unwrap()
        .owner;
    assert_eq!(owner, NONE, "no helper took the clipboard");
}

/// A display that requires a cookie works with the authority file named by
/// `XAUTHORITY` and refuses helpers without it.
#[test]
#[ignore = "requires Xvfb; run explicitly against an isolated local display"]
fn x11_clipboard_presents_the_display_cookie() {
    let display = Display::open_with_cookie();
    let text = "cookie 界".as_bytes();
    let _owner = display.copy(text);
    let (status, bytes) = display.paste(true);
    assert!(status.success());
    assert_eq!(bytes, text);
    let client = Client::connect(&display);
    let utf8 = client.atom("UTF8_STRING");
    assert_eq!(
        client.convert(client.window, utf8, utf8, CURRENT_TIME),
        utf8
    );
    assert_eq!(client.take(client.window, utf8).value, text);

    let home = tempfile::tempdir().unwrap();
    let without = |mode: &str| {
        let mut helper = display.helper(mode);
        helper.env_remove("XAUTHORITY").env("HOME", home.path());
        helper
    };
    let (status, bytes) = run(&mut without("--ede-x11-clipboard-read"));
    assert_eq!((status.code(), bytes.as_slice()), (Some(1), &b""[..]));
    let mut source = tempfile::tempfile().unwrap();
    source.write_all(b"refused").unwrap();
    let (status, ack) = run(without("--ede-x11-clipboard-write").stdin(source));
    assert_eq!((status.code(), ack.as_slice()), (Some(1), &b""[..]));
    assert_eq!(display.paste(true).1, text, "the first owner still serves");
}
