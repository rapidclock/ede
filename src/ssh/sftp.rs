//! The file transfer (SFTP) of a connection: version 3 of the protocol, as far
//! as ede uses it.
//!
//! [`Client`] turns requests into packets and packets into answers. It does no
//! input or output: the thread of the connection (see [`super::connect`]) moves
//! the bytes. Other threads ask through [`super::files`].
//!
//! Nothing that a server sends is taken on trust. An answer must carry the
//! number of a request that waits for it, have a type that fits this request,
//! and be exactly as long as what it holds. Anything else is
//! [`NotUnderstood`], which ends the connection.

use super::pipe::Wake;
use std::{
    collections::{HashMap, VecDeque},
    ffi::OsString,
    os::unix::ffi::OsStringExt,
    sync::mpsc::{Receiver, Sender, channel},
    time::{Duration, Instant},
};

/// ede's greeting (`SSH_FXP_INIT`), which offers version 3.
pub(super) const GREETING: [u8; 9] = [0, 0, 0, 5, 1, 0, 0, 0, 3];
/// The type of the server's answer (`SSH_FXP_VERSION`).
const VERSION: u8 = 2;
/// The largest packet that ede takes.
const PACKET: usize = 256 * 1024;
/// How many requests wait for their answers at a time.
pub(super) const AT_ONCE: usize = 64;
/// How many times as long as for others the server may need to have a file on
/// its disk.
const SLOW: u32 = 10;
/// How much ede reads with one request, when the server does not say what it
/// allows.
const READ: u32 = 32 * 1024;
/// The most that one read asks for. Its answer is a little longer.
const READ_MOST: u32 = 255 * 1024;
/// How much ede writes with one request. An answer to each keeps coming even on
/// a slow line, which tells that the server is there.
pub(super) const WRITE: usize = 32 * 1024;

const POSIX_RENAME: &str = "posix-rename@openssh.com";
const FSYNC: &str = "fsync@openssh.com";
const STATVFS: &str = "statvfs@openssh.com";
const LIMITS: &str = "limits@openssh.com";

/// The types of the server's answers.
const STATUS: u8 = 101;
const HANDLE: u8 = 102;
const DATA: u8 = 103;
const NAME: u8 = 104;
const ATTRIBUTES: u8 = 105;
const EXTENDED: u8 = 201;

/// The first bytes that a server sent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Start {
    /// More has to come.
    Incomplete,
    /// The answer to the greeting.
    Greeted,
    /// Something else. A program that starts at the login printed text.
    Garbled,
}

/// Look at what a server sent since the login.
pub(super) fn start(received: &[u8]) -> Start {
    let Some(length) = received.first_chunk() else {
        return Start::Incomplete;
    };
    let length = u32::from_be_bytes(*length) as usize;
    let is_answer = received.get(4).is_none_or(|kind| *kind == VERSION);
    // The type and a version number are five bytes.
    if !(5..=PACKET).contains(&length) || !is_answer {
        Start::Garbled
    } else if received.len() < 4 + length {
        Start::Incomplete
    } else {
        Start::Greeted
    }
}

/// The server sent something that is no answer to what ede asked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct NotUnderstood;

/// What a server says about a file. Each part can be missing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Attributes {
    pub size: Option<u64>,
    /// The numbers of the owner and the group.
    pub owner: Option<(u32, u32)>,
    /// The kind of file and the permissions, as in Unix.
    pub mode: Option<u32>,
    /// When it was last read and changed, in seconds.
    pub times: Option<(u32, u32)>,
}

/// How to open a file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Open {
    Read,
    /// Make a new file with these permissions, and fail when the name exists.
    New(u32),
}

/// What ede asks of a server. Paths and names are bytes.
#[derive(Clone, Debug)]
pub(super) enum Request {
    Open(Vec<u8>, Open),
    Close(Vec<u8>),
    /// Read this many bytes from this place on.
    Read(Vec<u8>, u64, u32),
    Write(Vec<u8>, u64, Vec<u8>),
    /// About the path itself, also when it is a link.
    Lstat(Vec<u8>),
    /// About what a link leads to.
    Stat(Vec<u8>),
    Fstat(Vec<u8>),
    Fsetstat(Vec<u8>, Attributes),
    OpenDir(Vec<u8>),
    ReadDir(Vec<u8>),
    /// Take a file or a link away.
    Remove(Vec<u8>),
    /// Make a folder with these permissions, and fail when the name exists.
    MakeFolder(Vec<u8>, u32),
    /// Take an empty folder away.
    RemoveFolder(Vec<u8>),
    /// Fails when the second name exists.
    Rename(Vec<u8>, Vec<u8>),
    /// Takes the place of a file with the second name, in one step.
    Replace(Vec<u8>, Vec<u8>),
    RealPath(Vec<u8>),
    Sync(Vec<u8>),
    Space(Vec<u8>),
    Limits,
}

/// What fits a request as its answer. Every request can also be refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Expected {
    Done,
    Handle,
    Data(u32),
    Names,
    Path,
    Attributes,
    Extended,
}

/// An answer of the server.
#[derive(Debug)]
pub(super) enum Answer {
    Done,
    Handle(Handle),
    Data(Vec<u8>),
    Names(Vec<Name>),
    Attributes(Attributes),
    Extended(Vec<u8>),
}

/// The server did not do what it was asked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Refused {
    pub code: u32,
    /// In the words of the server, or empty.
    pub text: Vec<u8>,
}

impl Refused {
    pub(super) const OK: u32 = 0;
    pub(super) const END: u32 = 1;
    pub(super) const NO_SUCH_FILE: u32 = 2;
    pub(super) const DENIED: u32 = 3;
    pub(super) const UNSUPPORTED: u32 = 8;
}

/// A name in a folder.
#[derive(Clone, Debug)]
pub(crate) struct Name {
    pub name: OsString,
    /// The line that the server shows for it, as `ls -l` does.
    pub line: Vec<u8>,
    pub attributes: Attributes,
}

/// An open file or folder of the server. It is closed when it is dropped.
#[derive(Debug)]
pub(super) struct Handle {
    bytes: Vec<u8>,
    closes: Option<(Sender<Vec<u8>>, Wake)>,
}

impl Handle {
    pub(super) fn bytes(&self) -> Vec<u8> {
        self.bytes.clone()
    }

    /// The request that closes it. Nothing is left to do then.
    pub(super) fn close(mut self) -> Request {
        self.closes = None;
        Request::Close(std::mem::take(&mut self.bytes))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if let Some((closes, wake)) = self.closes.take() {
            // A connection that ended has no open files.
            let _ = closes.send(std::mem::take(&mut self.bytes));
            wake.wake();
        }
    }
}

/// How a request ended. `None` when the connection ended before the answer.
pub(super) type Reply = Option<Result<Answer, Refused>>;

/// A request, and who waits for the answer.
pub(super) struct Job {
    pub request: Request,
    /// Comes back with the answer.
    pub tag: u64,
    pub to: Sender<(u64, Reply)>,
}

/// What the server can do beside the version 3 of the protocol, and how much
/// one read may ask for.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct Offers {
    pub replace: bool,
    pub sync: bool,
    pub space: bool,
    limits: bool,
    pub read: u32,
}

/// A request that waits for its answer.
struct Asked {
    expected: Expected,
    /// The place in the order of all requests.
    turn: u64,
    /// A server can need long for this one.
    is_slow: bool,
    tag: u64,
    to: Sender<(u64, Reply)>,
}

/// The state of the file transfer of one connection.
pub(super) struct Client {
    offers: Offers,
    /// What arrived and is no whole packet yet.
    received: Vec<u8>,
    /// What the server has to be sent next, and how much of it is sent.
    packets: Vec<u8>,
    sent: usize,
    waiting: VecDeque<Job>,
    asked: HashMap<u32, Asked>,
    /// The number of the next request, and its place in the order of all.
    number: u32,
    turn: u64,
    /// Since when the server has the oldest request before it.
    since: Instant,
    wake: Wake,
    closes: (Sender<Vec<u8>>, Receiver<Vec<u8>>),
}

impl Drop for Client {
    fn drop(&mut self) {
        let waiting = self.waiting.drain(..).map(|job| (job.to, job.tag));
        let asked = self.asked.drain().map(|(_, asked)| (asked.to, asked.tag));
        for (to, tag) in waiting.chain(asked) {
            let _ = to.send((tag, None));
        }
    }
}

impl Client {
    /// `received` starts with the answer to the greeting, as [`start`] found
    /// it.
    pub(super) fn new(mut received: Vec<u8>, wake: Wake) -> Result<Self, NotUnderstood> {
        let length = received.first_chunk().ok_or(NotUnderstood)?;
        let end = 4 + u32::from_be_bytes(*length) as usize;
        let mut greeting = Reader(received.get(5..end).ok_or(NotUnderstood)?);
        if greeting.number()? != 3 {
            return Err(NotUnderstood);
        }
        let mut offers = Offers {
            read: READ,
            ..Offers::default()
        };
        while !greeting.0.is_empty() {
            let (name, version) = (greeting.text()?, greeting.text()?);
            for (known, number, offer) in [
                (POSIX_RENAME, "1", &mut offers.replace),
                (FSYNC, "1", &mut offers.sync),
                (STATVFS, "2", &mut offers.space),
                (LIMITS, "1", &mut offers.limits),
            ] {
                *offer |= name == known.as_bytes() && version == number.as_bytes();
            }
        }
        received.drain(..end);
        let mut client = Self {
            offers,
            received: Vec::new(),
            packets: Vec::new(),
            sent: 0,
            waiting: VecDeque::new(),
            asked: HashMap::new(),
            number: 0,
            turn: 0,
            since: Instant::now(),
            wake,
            closes: channel(),
        };
        client.take(&received)?;
        Ok(client)
    }

    pub(super) fn offers(&self) -> Offers {
        self.offers
    }

    /// Whether the server says how much it allows at a time. Ask it with
    /// [`Request::Limits`], and pass the answer to [`Self::allow`].
    pub(super) fn has_limits(&self) -> bool {
        self.offers.limits
    }

    /// Take in the answer to [`Request::Limits`].
    pub(super) fn allow(&mut self, answer: &[u8]) -> Result<(), NotUnderstood> {
        let mut answer = Reader(answer);
        // The largest packet, read and write, and the number of open files.
        let [_, read, _, _] = answer.longs()?;
        // Zero stands for no limit that the server knows.
        if read > 0 {
            self.offers.read = u32::try_from(read).unwrap_or(READ_MOST).min(READ_MOST);
        }
        Ok(())
    }

    pub(super) fn ask(&mut self, job: Job) {
        self.waiting.push_back(job);
    }

    /// Take on what others want, which `jobs` gives, and close the files that
    /// nobody uses any more.
    ///
    /// A server gives the name of a closed file to the next one. So a file is
    /// closed behind everything that was asked about it. Whoever drops one has
    /// asked before that: the files are taken first, then the requests, and the
    /// files are closed behind them.
    pub(super) fn ask_all(&mut self, jobs: impl FnOnce() -> Vec<Job>) {
        let closes: Vec<_> = self.closes.1.try_iter().collect();
        self.waiting.extend(jobs());
        self.waiting.extend(closes.into_iter().map(|handle| Job {
            request: Request::Close(handle),
            tag: 0,
            // Nobody waits for the answer.
            to: channel().0,
        }));
    }

    /// The bytes that the server has to be sent next. Empty when there is
    /// nothing to send now.
    pub(super) fn outgoing(&mut self) -> &[u8] {
        if self.sent == self.packets.len() {
            self.packets.clear();
            self.sent = 0;
            while self.packets.len() < WRITE && self.asked.len() < AT_ONCE {
                let Some(Job { request, tag, to }) = self.waiting.pop_front() else {
                    break;
                };
                if self.asked.is_empty() {
                    self.since = Instant::now();
                }
                while self.asked.contains_key(&self.number) {
                    self.number = self.number.wrapping_add(1);
                }
                let asked = Asked {
                    is_slow: matches!(request, Request::Sync(_)),
                    expected: write_request(&mut self.packets, self.number, &request),
                    turn: self.turn,
                    tag,
                    to,
                };
                self.asked.insert(self.number, asked);
                self.number = self.number.wrapping_add(1);
                self.turn += 1;
            }
        }
        &self.packets[self.sent..]
    }

    /// The first `count` bytes of [`Self::outgoing`] are on their way.
    pub(super) fn sent(&mut self, count: usize) {
        self.sent += count;
    }

    /// The request that waits the longest, and its number.
    fn oldest(&self) -> Option<(u32, &Asked)> {
        let oldest = self.asked.iter().min_by_key(|(_, asked)| asked.turn);
        oldest.map(|(number, asked)| (*number, asked))
    }

    /// How much longer the server may leave the oldest request before it
    /// without an answer, when it has `limit` for each. Answers to others do not
    /// count, and neither does what is sent. A slow or busy disk can need much
    /// longer than that for a file that was written, and the server does nothing
    /// else meanwhile. No request has less than `least`.
    pub(super) fn left(&self, limit: Duration, least: Duration) -> Option<Duration> {
        let (_, oldest) = self.oldest()?;
        let limit = if oldest.is_slow { limit * SLOW } else { limit };
        Some(limit.max(least).saturating_sub(self.since.elapsed()))
    }

    /// Take in what the server sent.
    pub(super) fn take(&mut self, bytes: &[u8]) -> Result<(), NotUnderstood> {
        self.received.extend_from_slice(bytes);
        let mut start = 0;
        while let Some(length) = self.received[start..].first_chunk() {
            let length = u32::from_be_bytes(*length) as usize;
            // The type and the number of the request are five bytes.
            if !(5..=PACKET).contains(&length) {
                return Err(NotUnderstood);
            }
            let Some(packet) = self.received.get(start + 4..start + 4 + length) else {
                break;
            };
            let (kind, mut content) = (packet[0], Reader(&packet[1..]));
            let number = content.number()?;
            if self.oldest().is_some_and(|(oldest, _)| oldest == number) {
                self.since = Instant::now();
            }
            let asked = self.asked.remove(&number).ok_or(NotUnderstood)?;
            let answer = answer(kind, content, asked.expected).inspect_err(|_| {
                // Whoever waits for this one learns that the connection ends.
                let _ = asked.to.send((asked.tag, None));
            })?;
            let answer = answer.map(|parsed| match parsed {
                Parsed::Handle(bytes) => Answer::Handle(Handle {
                    bytes,
                    closes: Some((self.closes.0.clone(), self.wake.clone())),
                }),
                Parsed::Other(answer) => answer,
            });
            // An answer that nobody waits for any more is dropped, and a file
            // that it opened is closed with it.
            let _ = asked.to.send((asked.tag, Some(answer)));
            start += 4 + length;
        }
        self.received.drain(..start);
        // A long answer on a slow line: its number stands behind the length
        // and the type.
        let number = self.received.get(5..).and_then(|rest| rest.first_chunk());
        let number = number.map(|number| u32::from_be_bytes(*number));
        if !bytes.is_empty()
            && number.is_some()
            && number == self.oldest().map(|(oldest, _)| oldest)
        {
            self.since = Instant::now();
        }
        Ok(())
    }
}

/// An answer before an open file knows how it is closed.
enum Parsed {
    Handle(Vec<u8>),
    Other(Answer),
}

/// Read an answer of the type `kind`.
fn answer(
    kind: u8,
    mut content: Reader,
    expected: Expected,
) -> Result<Result<Parsed, Refused>, NotUnderstood> {
    let parsed = match (kind, expected) {
        (STATUS, _) => {
            let code = content.number()?;
            // Old servers leave the text out, or the language that it is in.
            let text = if content.0.is_empty() {
                &[]
            } else {
                content.text()?
            };
            if !content.0.is_empty() {
                content.text()?;
            }
            content.end()?;
            return match (code, expected) {
                (Refused::OK, Expected::Done) => Ok(Ok(Parsed::Other(Answer::Done))),
                // It did something, and does not say what.
                (Refused::OK, _) => Err(NotUnderstood),
                _ => Ok(Err(Refused {
                    code,
                    text: text.to_vec(),
                })),
            };
        }
        (HANDLE, Expected::Handle) => Parsed::Handle(content.text()?.to_vec()),
        (DATA, Expected::Data(most)) => {
            let data = content.text()?;
            // Without a byte, ede would ask for the same one for ever.
            if data.is_empty() || data.len() > most as usize {
                return Err(NotUnderstood);
            }
            Parsed::Other(Answer::Data(data.to_vec()))
        }
        (NAME, Expected::Names | Expected::Path) => {
            let count = content.number()?;
            if expected == Expected::Path && count != 1 {
                return Err(NotUnderstood);
            }
            let mut names = Vec::new();
            for _ in 0..count {
                names.push(Name {
                    name: OsString::from_vec(content.text()?.to_vec()),
                    line: content.text()?.to_vec(),
                    attributes: content.attributes()?,
                });
            }
            Parsed::Other(Answer::Names(names))
        }
        (ATTRIBUTES, Expected::Attributes) => {
            Parsed::Other(Answer::Attributes(content.attributes()?))
        }
        (EXTENDED, Expected::Extended) => {
            Parsed::Other(Answer::Extended(std::mem::take(&mut content.0).to_vec()))
        }
        _ => return Err(NotUnderstood),
    };
    content.end()?;
    Ok(Ok(parsed))
}

/// How many bytes a file system has left for a user, from the answer to
/// [`Request::Space`].
pub(super) fn space(answer: &[u8]) -> Option<u64> {
    let values: [u64; 11] = Reader(answer).longs().ok()?;
    // The size of a block, and how many are free for users.
    values[1].checked_mul(values[4])
}

/// Reads the parts of a packet.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn number(&mut self) -> Result<u32, NotUnderstood> {
        let (number, rest) = self.0.split_first_chunk().ok_or(NotUnderstood)?;
        self.0 = rest;
        Ok(u32::from_be_bytes(*number))
    }

    fn long(&mut self) -> Result<u64, NotUnderstood> {
        let (number, rest) = self.0.split_first_chunk().ok_or(NotUnderstood)?;
        self.0 = rest;
        Ok(u64::from_be_bytes(*number))
    }

    /// All that is left, as `N` long numbers.
    fn longs<const N: usize>(&mut self) -> Result<[u64; N], NotUnderstood> {
        let mut longs = [0; N];
        for long in &mut longs {
            *long = self.long()?;
        }
        self.end()?;
        Ok(longs)
    }

    /// Bytes with their length before them.
    fn text(&mut self) -> Result<&'a [u8], NotUnderstood> {
        let length = self.number()? as usize;
        let (text, rest) = self.0.split_at_checked(length).ok_or(NotUnderstood)?;
        self.0 = rest;
        Ok(text)
    }

    fn attributes(&mut self) -> Result<Attributes, NotUnderstood> {
        let flags = self.number()?;
        let mut attributes = Attributes::default();
        if flags & HAS_SIZE != 0 {
            attributes.size = Some(self.long()?);
        }
        if flags & HAS_OWNER != 0 {
            attributes.owner = Some((self.number()?, self.number()?));
        }
        if flags & HAS_MODE != 0 {
            attributes.mode = Some(self.number()?);
        }
        if flags & HAS_TIMES != 0 {
            attributes.times = Some((self.number()?, self.number()?));
        }
        if flags & HAS_MORE != 0 {
            for _ in 0..self.number()? {
                self.text()?;
                self.text()?;
            }
        }
        Ok(attributes)
    }

    /// Nothing is left.
    fn end(&self) -> Result<(), NotUnderstood> {
        self.0.is_empty().then_some(()).ok_or(NotUnderstood)
    }
}

/// Which parts [`Attributes`] have in a packet.
const HAS_SIZE: u32 = 1;
const HAS_OWNER: u32 = 2;
const HAS_MODE: u32 = 4;
const HAS_TIMES: u32 = 8;
const HAS_MORE: u32 = 1 << 31;

/// Add the packet of a request to `packets`. The result is what fits as its
/// answer.
fn write_request(packets: &mut Vec<u8>, number: u32, request: &Request) -> Expected {
    let start = packets.len();
    packets.extend([0; 4]);
    let mut packet = Writer(packets);
    let (kind, expected) = match request {
        Request::Open(..) => (3, Expected::Handle),
        Request::Close(_) => (4, Expected::Done),
        Request::Read(_, _, length) => (5, Expected::Data(*length)),
        Request::Write(..) => (6, Expected::Done),
        Request::Lstat(_) => (7, Expected::Attributes),
        Request::Fstat(_) => (8, Expected::Attributes),
        Request::Fsetstat(..) => (10, Expected::Done),
        Request::OpenDir(_) => (11, Expected::Handle),
        Request::ReadDir(_) => (12, Expected::Names),
        Request::Remove(_) => (13, Expected::Done),
        Request::MakeFolder(..) => (14, Expected::Done),
        Request::RemoveFolder(_) => (15, Expected::Done),
        Request::RealPath(_) => (16, Expected::Path),
        Request::Stat(_) => (17, Expected::Attributes),
        Request::Rename(..) => (18, Expected::Done),
        Request::Replace(..) | Request::Sync(_) => (200, Expected::Done),
        Request::Space(_) | Request::Limits => (200, Expected::Extended),
    };
    packet.0.push(kind);
    packet.number(number);
    match request {
        Request::Open(path, open) => {
            packet.text(path);
            match open {
                Open::Read => {
                    packet.number(1);
                    packet.attributes(&Attributes::default());
                }
                Open::New(mode) => {
                    // Write, create, and fail when it exists.
                    packet.number(0x02 | 0x08 | 0x20);
                    packet.attributes(&Attributes {
                        mode: Some(*mode),
                        ..Attributes::default()
                    });
                }
            }
        }
        Request::Close(text)
        | Request::Lstat(text)
        | Request::Stat(text)
        | Request::Fstat(text)
        | Request::OpenDir(text)
        | Request::ReadDir(text)
        | Request::Remove(text)
        | Request::RemoveFolder(text)
        | Request::RealPath(text) => packet.text(text),
        Request::MakeFolder(path, mode) => {
            packet.text(path);
            packet.attributes(&Attributes {
                mode: Some(*mode),
                ..Attributes::default()
            });
        }
        Request::Read(handle, offset, length) => {
            packet.text(handle);
            packet.0.extend(offset.to_be_bytes());
            packet.number(*length);
        }
        Request::Write(handle, offset, data) => {
            packet.text(handle);
            packet.0.extend(offset.to_be_bytes());
            packet.text(data);
        }
        Request::Fsetstat(handle, attributes) => {
            packet.text(handle);
            packet.attributes(attributes);
        }
        Request::Rename(from, to) => {
            packet.text(from);
            packet.text(to);
        }
        Request::Replace(from, to) => {
            packet.text(POSIX_RENAME.as_bytes());
            packet.text(from);
            packet.text(to);
        }
        Request::Sync(handle) => {
            packet.text(FSYNC.as_bytes());
            packet.text(handle);
        }
        Request::Space(path) => {
            packet.text(STATVFS.as_bytes());
            packet.text(path);
        }
        Request::Limits => packet.text(LIMITS.as_bytes()),
    }
    let length = u32::try_from(packets.len() - start - 4).expect("a packet of ede is short");
    packets[start..start + 4].copy_from_slice(&length.to_be_bytes());
    expected
}

/// Writes the parts of a packet.
struct Writer<'a>(&'a mut Vec<u8>);

impl Writer<'_> {
    fn number(&mut self, number: u32) {
        self.0.extend(number.to_be_bytes());
    }

    fn text(&mut self, text: &[u8]) {
        self.number(u32::try_from(text.len()).expect("a text of ede is short"));
        self.0.extend(text);
    }

    fn attributes(&mut self, attributes: &Attributes) {
        let Attributes {
            size,
            owner,
            mode,
            times,
        } = attributes;
        let flag = |is_there: bool, flag: u32| if is_there { flag } else { 0 };
        self.number(
            flag(size.is_some(), HAS_SIZE)
                | flag(owner.is_some(), HAS_OWNER)
                | flag(mode.is_some(), HAS_MODE)
                | flag(times.is_some(), HAS_TIMES),
        );
        if let Some(size) = size {
            self.0.extend(size.to_be_bytes());
        }
        for (one, other) in owner.iter() {
            self.number(*one);
            self.number(*other);
        }
        if let Some(mode) = mode {
            self.number(*mode);
        }
        for (one, other) in times.iter() {
            self.number(*one);
            self.number(*other);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_is_told_from_text() {
        let answer = [0, 0, 0, 7, 2, 0, 0, 0, 3, b'x', b'y'];
        for end in 0..answer.len() {
            assert_eq!(start(&answer[..end]), Start::Incomplete, "{end}");
        }
        assert_eq!(start(&answer), Start::Greeted);
        assert_eq!(start(&[&answer[..], b"more"].concat()), Start::Greeted);
        assert_eq!(start(b"Wel"), Start::Incomplete);
        assert_eq!(start(b"Welcome"), Start::Garbled);
        assert_eq!(start(&[0, 0, 0, 5, 101]), Start::Garbled, "another type");
        assert_eq!(start(&[0, 0, 0, 4]), Start::Garbled, "too short");
        assert_eq!(start(&[0, 4, 0, 0]), Start::Incomplete, "256 KiB");
        assert_eq!(start(&[0, 4, 0, 1]), Start::Garbled, "over 256 KiB");
    }

    /// A packet with these parts.
    fn packet(parts: &[&[u8]]) -> Vec<u8> {
        let content = parts.concat();
        let length = u32::try_from(content.len()).unwrap();
        [&length.to_be_bytes(), &content[..]].concat()
    }

    fn text(text: &[u8]) -> Vec<u8> {
        packet(&[text])
    }

    fn number(number: u32) -> [u8; 4] {
        number.to_be_bytes()
    }

    fn greeting(offers: &[(&str, &str)]) -> Vec<u8> {
        let offers = offers.iter();
        let offers: Vec<_> = offers
            .flat_map(|(name, version)| [text(name.as_bytes()), text(version.as_bytes())])
            .flatten()
            .collect();
        packet(&[&[VERSION], &number(3), &offers])
    }

    /// A client after the greeting, and what woke its thread.
    fn client() -> (Client, super::super::pipe::Woken) {
        let (wake, woken) = Wake::new().unwrap();
        (Client::new(greeting(&[]), wake).unwrap(), woken)
    }

    type Replies = Receiver<(u64, Reply)>;

    /// Ask for `request`. The number of the first request is 0.
    fn ask(client: &mut Client, request: Request) -> Replies {
        let (to, replies) = channel();
        let job = Job {
            request,
            tag: 7,
            to,
        };
        client.ask(job);
        replies
    }

    fn send_all(client: &mut Client) -> Vec<u8> {
        client.ask_all(Vec::new);
        let mut all = Vec::new();
        loop {
            let some = client.outgoing().to_vec();
            if some.is_empty() {
                return all;
            }
            client.sent(some.len());
            all.extend(some);
        }
    }

    fn status(request: u32, code: u32) -> Vec<u8> {
        packet(&[
            &[STATUS],
            &number(request),
            &number(code),
            &text(b"why"),
            &text(b"en"),
        ])
    }

    #[test]
    fn the_greeting_tells_what_a_server_can_do() {
        let (wake, _woken) = Wake::new().unwrap();
        let offers = |offers: &[(&str, &str)]| {
            let client = Client::new(greeting(offers), wake.clone()).unwrap();
            (client.offers(), client.has_limits())
        };
        let none = Offers {
            read: READ,
            ..Offers::default()
        };
        assert_eq!(offers(&[]), (none, false));
        let all = [
            (POSIX_RENAME, "1"),
            ("other@x", "9"),
            (STATVFS, "2"),
            (FSYNC, "1"),
            (LIMITS, "1"),
        ];
        let (found, has_limits) = offers(&all);
        assert!(found.replace && found.sync && found.space && has_limits);
        let (found, _) = offers(&[(POSIX_RENAME, "2"), (STATVFS, "1")]);
        assert_eq!(found, none, "other versions are other things");
        for bad in [
            packet(&[&[VERSION], &number(2)]),
            packet(&[&[VERSION], &number(3), &text(b"name")]),
            packet(&[&[VERSION], &number(3), &number(9)]),
            [greeting(&[]), status(0, 0)].concat(),
        ] {
            assert!(Client::new(bad.clone(), wake.clone()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_server_sets_how_much_is_read_at_a_time() {
        let (mut client, _woken) = client();
        let limits = |read: u64| [9, read, 9, 9].map(u64::to_be_bytes).concat();
        for (said, taken) in [
            (0, READ),
            (1000, 1000),
            (261_120, 261_120),
            (u64::MAX, READ_MOST),
        ] {
            client.allow(&limits(said)).unwrap();
            assert_eq!(client.offers().read, taken);
        }
        assert!(client.allow(&limits(1)[1..]).is_err());
        assert!(client.allow(&[0; 40]).is_err());
    }

    #[test]
    fn answers_come_back_in_any_order_and_in_pieces() {
        let (mut client, _woken) = client();
        let lstat = ask(&mut client, Request::Lstat(b"/a".into()));
        let done = ask(&mut client, Request::Remove(b"/b".into()));
        let sent = send_all(&mut client);
        assert_eq!(
            sent,
            [
                packet(&[&[7], &number(0), &text(b"/a")]),
                packet(&[&[13], &number(1), &text(b"/b")]),
            ]
            .concat()
        );
        let attributes = packet(&[
            &[ATTRIBUTES],
            &number(0),
            &number(HAS_SIZE | HAS_OWNER | HAS_MODE | HAS_TIMES | HAS_MORE),
            &5_u64.to_be_bytes(),
            &number(1),
            &number(2),
            &number(0o100_644),
            &number(3),
            &number(4),
            &number(1),
            &text(b"x"),
            &text(b"y"),
        ]);
        for byte in [status(1, 0), attributes].concat() {
            client.take(&[byte]).unwrap();
        }
        assert!(matches!(done.try_recv(), Ok((7, Some(Ok(Answer::Done))))));
        let Ok((7, Some(Ok(Answer::Attributes(attributes))))) = lstat.try_recv() else {
            panic!("no attributes");
        };
        assert_eq!(
            attributes,
            Attributes {
                size: Some(5),
                owner: Some((1, 2)),
                mode: Some(0o100_644),
                times: Some((3, 4)),
            }
        );
        assert!(
            client
                .left(Duration::from_secs(60), Duration::ZERO)
                .is_none()
        );
    }

    /// Every way in which an answer can fail to fit its request.
    #[test]
    fn an_answer_that_does_not_fit_is_not_understood() {
        let read = || Request::Read(b"h".into(), 0, 4);
        let names = |count: u32, names: usize| {
            let one = [text(b"n"), text(b"line"), number(0).to_vec()].concat();
            packet(&[&[NAME], &number(0), &number(count), &one.repeat(names)])
        };
        let list = || Request::ReadDir(b"h".into());
        let path = || Request::RealPath(b"p".into());
        let good = [
            (read(), packet(&[&[DATA], &number(0), &text(b"1234")])),
            (read(), status(0, 1)),
            (list(), names(2, 2)),
            (list(), names(0, 0)),
            (path(), names(1, 1)),
            // Without a text, and without its language.
            (read(), packet(&[&[STATUS], &number(0), &number(4)])),
            (
                read(),
                packet(&[&[STATUS], &number(0), &number(4), &text(b"x")]),
            ),
        ];
        for (request, answer) in good {
            let (mut client, _woken) = client();
            let replies = ask(&mut client, request);
            send_all(&mut client);
            assert_eq!(client.take(&answer), Ok(()), "{answer:?}");
            assert!(replies.try_recv().unwrap().1.is_some());
        }
        let bad = [
            ("another number", read(), status(1, 4)),
            ("another type", read(), names(1, 1)),
            ("no such type", read(), packet(&[&[99], &number(0)])),
            ("done, without data", read(), status(0, 0)),
            ("done, without attributes", path(), status(0, 0)),
            (
                "more than asked",
                read(),
                packet(&[&[DATA], &number(0), &text(b"12345")]),
            ),
            (
                "no data",
                read(),
                packet(&[&[DATA], &number(0), &text(b"")]),
            ),
            (
                "a text over the end",
                read(),
                packet(&[&[DATA], &number(0), &number(5), b"1234"]),
            ),
            (
                "something after the end",
                read(),
                packet(&[&[DATA], &number(0), &text(b"12"), b"x"]),
            ),
            ("fewer names", list(), names(3, 2)),
            ("more names", list(), names(1, 2)),
            ("names without end", list(), names(u32::MAX, 0)),
            ("two paths", path(), names(2, 2)),
            ("no path", path(), names(0, 0)),
            ("300 KiB", read(), number(300 * 1024).to_vec()),
            ("too short", read(), number(4).to_vec()),
        ];
        for (what, request, answer) in bad {
            let (mut client, _woken) = client();
            let replies = ask(&mut client, request);
            send_all(&mut client);
            assert_eq!(client.take(&answer), Err(NotUnderstood), "{what}");
            drop(client);
            assert!(replies.try_recv().unwrap().1.is_none(), "{what}");
        }
        let (mut client, _woken) = client();
        assert_eq!(
            client.take(&status(0, 0)),
            Err(NotUnderstood),
            "nothing was asked"
        );
        let (mut client, _woken) = self::client();
        let _replies = ask(&mut client, read());
        send_all(&mut client);
        client.take(&status(0, 1)).unwrap();
        assert_eq!(client.take(&status(0, 1)), Err(NotUnderstood), "twice");
    }

    #[test]
    fn a_limited_number_waits_at_a_time() {
        let (mut client, _woken) = client();
        let replies: Vec<_> = (0..AT_ONCE + 2)
            .map(|_| ask(&mut client, Request::Stat(b"/a".into())))
            .collect();
        let one = packet(&[&[17], &number(0), &text(b"/a")]).len();
        assert_eq!(send_all(&mut client).len(), AT_ONCE * one);
        assert!(
            client
                .left(Duration::from_secs(60), Duration::ZERO)
                .is_some()
        );
        client.take(&status(5, 2)).unwrap();
        assert_eq!(send_all(&mut client).len(), one);
        assert!(matches!(replies[5].try_recv(), Ok((7, Some(Err(_))))));
        drop(client);
        for (at, replies) in replies.iter().enumerate().filter(|(at, _)| *at != 5) {
            assert!(matches!(replies.try_recv(), Ok((7, None))), "{at}");
        }
    }

    #[test]
    fn a_file_that_nobody_waits_for_is_closed() {
        let handle = |request: u32| packet(&[&[HANDLE], &number(request), &text(b"h")]);
        let close = |request: u32| packet(&[&[4], &number(request), &text(b"h")]);
        let open = || Request::Open(b"/a".into(), Open::Read);
        let (mut client, woken) = client();
        // Nobody waits, the answer is dropped, and the file itself is.
        drop(ask(&mut client, open()));
        send_all(&mut client);
        client.take(&handle(0)).unwrap();
        assert_eq!(send_all(&mut client), close(1));
        for look in [false, true] {
            let replies = ask(&mut client, open());
            send_all(&mut client);
            let number = client.number - 1;
            client.take(&handle(number)).unwrap();
            if look {
                let (_, Some(Ok(Answer::Handle(handle)))) = replies.recv().unwrap() else {
                    panic!("no file");
                };
                assert_eq!(handle.bytes(), b"h");
            }
            drop(replies);
            assert_eq!(send_all(&mut client), close(number + 1));
        }
        assert!(super::super::pipe::is_closed(&woken), "the thread is woken");

        let replies = ask(&mut client, open());
        send_all(&mut client);
        let number = client.number - 1;
        client.take(&handle(number)).unwrap();
        let (_, Some(Ok(Answer::Handle(handle)))) = replies.recv().unwrap() else {
            panic!("no file");
        };
        let _replies = ask(&mut client, handle.close());
        assert_eq!(send_all(&mut client), close(number + 1), "closed once");
        assert!(send_all(&mut client).is_empty());
    }

    /// Someone gives a file up while requests about it still wait. The server
    /// would have the next file under the same name.
    #[test]
    fn a_file_is_closed_behind_what_was_asked_about_it() {
        let write = || {
            let (to, _) = channel();
            let request = Request::Write(b"h".into(), 0, b"x".into());
            Job {
                request,
                tag: 0,
                to,
            }
        };
        let kinds = |packets: &[u8]| {
            let mut rest = packets;
            let mut kinds = Vec::new();
            while let Some((length, content)) = rest.split_first_chunk() {
                kinds.push(content[0]);
                rest = &content[u32::from_be_bytes(*length) as usize..];
            }
            kinds
        };
        let (mut client, _woken) = client();
        let mut open = || {
            let replies = ask(&mut client, Request::Open(b"/a".into(), Open::Read));
            send_all(&mut client);
            let number = client.number - 1;
            let answer = packet(&[&[HANDLE], &number.to_be_bytes(), &text(b"h")]);
            client.take(&answer).unwrap();
            replies.recv().unwrap()
        };
        let (one, other) = (open(), open());
        client.ask(write());
        client.ask_all(|| {
            drop(one);
            vec![write()]
        });
        // The file was given up after its requests were looked for: there can
        // be more of them.
        assert_eq!(kinds(client.outgoing()), [6, 6]);
        client.sent(client.packets.len());
        drop(other);
        client.ask_all(|| vec![write(), write()]);
        assert_eq!(kinds(client.outgoing()), [6, 6, 4, 4]);
    }

    /// A request that the server leaves lying is noticed, whatever else goes
    /// on.
    #[test]
    fn only_the_oldest_request_tells_that_a_server_is_silent() {
        let (mut client, _woken) = client();
        let limit = Duration::from_secs(60);
        let is_new =
            |client: &Client| client.left(limit, Duration::ZERO).unwrap() > Duration::from_secs(10);
        let age = |client: &mut Client| {
            client.since = Instant::now().checked_sub(Duration::from_secs(60)).unwrap();
        };
        let _replies: Vec<_> = (0..4)
            .map(|_| ask(&mut client, Request::Read(b"h".into(), 0, 9)))
            .collect();
        send_all(&mut client);
        age(&mut client);
        // More requests, and answers to others, also a part of one.
        let _more = ask(&mut client, Request::Stat(b"/a".into()));
        send_all(&mut client);
        client.take(&status(2, 1)).unwrap();
        client.take(&status(3, 1)[..9]).unwrap();
        client.take(&status(3, 1)[9..]).unwrap();
        client.take(&[]).unwrap();
        assert!(!is_new(&client));
        // A long answer that comes in pieces, and the turn of the next one.
        let answer = packet(&[&[DATA], &number(0), &text(b"123456789")]);
        client.take(&answer[..8]).unwrap();
        assert!(!is_new(&client), "nobody knows yet whose it is");
        client.take(&answer[8..9]).unwrap();
        assert!(is_new(&client));
        age(&mut client);
        client.take(&answer[9..12]).unwrap();
        assert!(is_new(&client));
        age(&mut client);
        client.take(&[]).unwrap();
        assert!(!is_new(&client));
        client.take(&answer[12..]).unwrap();
        assert!(is_new(&client));
        client.take(&status(1, 1)).unwrap();
        client.take(&status(4, 2)).unwrap();
        assert!(client.left(limit, Duration::ZERO).is_none());
        // What waits behind a slow disk is not left lying.
        let _synced = ask(&mut client, Request::Sync(b"h".into()));
        let _behind = ask(&mut client, Request::Stat(b"/a".into()));
        send_all(&mut client);
        age(&mut client);
        let left = client.left(limit, Duration::ZERO).unwrap();
        assert!(left > 8 * limit && left <= 9 * limit, "{left:?}");
        client.take(&status(5, 0)).unwrap();
        assert!(client.left(limit, Duration::ZERO).unwrap() <= limit);
        age(&mut client);
        assert_eq!(client.left(limit, Duration::ZERO), Some(Duration::ZERO));
    }

    #[test]
    fn requests_are_written_as_the_protocol_says() {
        let written = |request: Request| {
            let mut packets = Vec::new();
            write_request(&mut packets, 9, &request);
            packets
        };
        let long = |long: u64| long.to_be_bytes();
        let nine = number(9);
        assert_eq!(
            written(Request::Open(b"/a".into(), Open::New(0o600))),
            packet(&[
                &[3],
                &nine,
                &text(b"/a"),
                &number(0x2a),
                &number(HAS_MODE),
                &number(0o600)
            ])
        );
        assert_eq!(
            written(Request::Open(b"/a".into(), Open::Read)),
            packet(&[&[3], &nine, &text(b"/a"), &number(1), &number(0)])
        );
        assert_eq!(
            written(Request::Read(b"h".into(), 1 << 40, 8)),
            packet(&[&[5], &nine, &text(b"h"), &long(1 << 40), &number(8)])
        );
        assert_eq!(
            written(Request::Write(b"h".into(), 3, b"xy".into())),
            packet(&[&[6], &nine, &text(b"h"), &long(3), &text(b"xy")])
        );
        assert_eq!(
            written(Request::Rename(b"/a".into(), b"/b".into())),
            packet(&[&[18], &nine, &text(b"/a"), &text(b"/b")])
        );
        assert_eq!(
            written(Request::MakeFolder(b"/a".into(), 0o777)),
            packet(&[
                &[14],
                &nine,
                &text(b"/a"),
                &number(HAS_MODE),
                &number(0o777)
            ])
        );
        assert_eq!(
            written(Request::RemoveFolder(b"/a".into())),
            packet(&[&[15], &nine, &text(b"/a")])
        );
        assert_eq!(
            written(Request::Replace(b"/a".into(), b"/b".into())),
            packet(&[
                &[200],
                &nine,
                &text(b"posix-rename@openssh.com"),
                &text(b"/a"),
                &text(b"/b")
            ])
        );
        let attributes = Attributes {
            size: Some(1),
            owner: Some((2, 3)),
            mode: Some(4),
            times: Some((5, 6)),
        };
        assert_eq!(
            written(Request::Fsetstat(b"h".into(), attributes)),
            packet(&[
                &[10],
                &nine,
                &text(b"h"),
                &number(15),
                &long(1),
                &[2, 3, 4, 5, 6].map(number).concat()
            ])
        );
    }

    #[test]
    fn free_space_is_what_users_can_have() {
        let mut values = [0_u64; 11];
        (values[1], values[3], values[4]) = (4096, 999, 10);
        let answer = |values: [u64; 11]| values.map(u64::to_be_bytes).concat();
        assert_eq!(space(&answer(values)), Some(40_960));
        values[4] = u64::MAX;
        assert_eq!(space(&answer(values)), None);
        assert_eq!(space(&[0; 87]), None);
    }
}
