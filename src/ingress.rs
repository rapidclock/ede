//! Sole terminal reader: bounded VT decoding and streaming bracketed-paste staging.
//!
//! Crossterm's complete-string paste event is deliberately bypassed. One reader
//! thread owns stdin, parses keys/mouse/protocol replies, and stages paste bytes
//! directly to a private file. Bounded queues apply backpressure to the terminal.
//! While a question of `ssh` is open, and for a moment after it has closed by itself,
//! a paste goes into the locked memory for its answer and never into a file. A typed
//! character waits there too. The reader decides what each of them is for: it alone
//! knows when the user typed it.
use crate::{
    document::Cancellation,
    input::{Answering, Input, QUICK_CLICK},
    spool::Spool,
    ssh::secret::{self, Held, Secret, Vault, wipe},
    working_folder::WorkingFolder,
};
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use nix::poll::{PollFd, PollFlags, poll};
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Read},
    os::fd::{AsFd, AsRawFd},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Bounded reader owner. Stop is independent of event queue capacity.
pub(crate) struct Ingress {
    inbox: Receiver<io::Result<Report>>,
    vault: Vault,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

/// What the reader queues for ede.
enum Report {
    Input(Input),
    /// A key for the question with this number, whose character waits in the vault.
    /// Here it is a blank.
    Hidden(u64, KeyEvent),
}

impl Report {
    /// The input itself. `None` for a character that was wiped, as ede ends.
    fn open(self, vault: &Vault) -> Option<Input> {
        match self {
            Self::Input(input) => Some(input),
            Self::Hidden(question, mut key) => {
                key.code = KeyCode::Char(vault.take_key()?);
                Some(Input::ForQuestion(question, Answering::Key(key)))
            }
        }
    }

    /// The number of the question that it is for.
    fn question(&self) -> Option<u64> {
        match self {
            Self::Hidden(question, _) | Self::Input(Input::ForQuestion(question, _)) => {
                Some(*question)
            }
            Self::Input(_) => None,
        }
    }
}

impl Ingress {
    /// Spawn after raw mode acquisition; no second terminal reader may run concurrently.
    ///
    /// `baseline` is the terminal size the caller laid out with; the reader
    /// reports any difference from it as a resize. Pastes are staged in
    /// `folder`. The reader starts before that folder is known, and waits for
    /// it only when a paste comes first. `vault` says when a paste is a
    /// secret, and takes it.
    pub fn new(
        tty: Option<File>,
        baseline: (u16, u16),
        folder: WorkingFolder,
        vault: Vault,
    ) -> io::Result<Self> {
        let (sender, inbox) = mpsc::sync_channel(256);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let kept = vault.clone();
        let worker = thread::Builder::new()
            .name("ede-input".into())
            .spawn(move || {
                let parser = Parser::new(folder, vault, stopping.clone());
                let result = match tty {
                    Some(tty) => read_terminal(tty, true, baseline, parser, &sender, &stopping),
                    None => {
                        let input = io::stdin().lock();
                        read_terminal(input, false, baseline, parser, &sender, &stopping)
                    }
                };
                if let Err(error) = result {
                    send(&sender, Err(error), &stopping);
                }
            })?;
        Ok(Self {
            inbox,
            vault: kept,
            stop,
            worker: Some(worker),
        })
    }
    /// Request shutdown before terminal restoration; this never waits for disk I/O.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }
    /// Join only after terminal restoration; a filesystem call may delay reader exit.
    pub fn join(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
    /// Wait only for the event loop's bounded polling interval.
    pub fn input(&self, timeout: Duration) -> io::Result<Option<Input>> {
        match self.inbox.recv_timeout(timeout) {
            Ok(report) => report.map(|report| report.open(&self.vault)),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(_) => Err(io::Error::other("Terminal input closed")),
        }
    }
}
impl Drop for Ingress {
    /// Panic paths request cancellation without waiting while terminal modes may still be held.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}
/// A full queue blocks only this reader and checks shutdown every millisecond.
fn send(
    sender: &SyncSender<io::Result<Report>>,
    mut input: io::Result<Report>,
    stop: &AtomicBool,
) -> bool {
    loop {
        if stop.load(Ordering::Acquire) {
            return false;
        }
        match sender.try_send(input) {
            Ok(()) => return true,
            Err(TrySendError::Full(value)) => {
                input = value;
                thread::sleep(Duration::from_millis(1));
            }
            Err(TrySendError::Disconnected(_)) => return false,
        }
    }
}

/// Send what the terminal reported. When a key is for a question, it names that one.
fn send_input(
    sender: &SyncSender<io::Result<Report>>,
    input: Input,
    vault: &Vault,
    stop: &AtomicBool,
) -> bool {
    match &input {
        Input::FocusLost => vault.goes_away(true),
        // Not every terminal says that it has the focus again.
        Input::FocusGained | Input::Key(_) | Input::PasteStarted(_) | Input::ForQuestion(..) => {
            vault.goes_away(false);
        }
        _ => {}
    }
    let question = match &input {
        // Escape is no part of an answer. It ends what is open.
        Input::Key(key) if key.code == KeyCode::Esc => vault.open_question(),
        Input::Key(_) => vault.question(),
        _ => None,
    };
    let report = match (input, question) {
        (Input::Key(key), Some(question)) => hide(question, key, vault, stop),
        (input, _) => Some(Report::Input(input)),
    };
    let Some(report) = report else {
        return false;
    };
    if let Some(question) = report.question() {
        vault.goes_on(question);
    }
    send(sender, Ok(report), stop)
}

/// A key for this question. Its character goes into the vault, because it can be one of
/// a secret. `None` when ede ends.
fn hide(question: u64, mut key: KeyEvent, vault: &Vault, stop: &AtomicBool) -> Option<Report> {
    if let KeyCode::Char(ch) = key.code {
        loop {
            match vault.hold_key(ch) {
                Held::Yes => {
                    key.code = KeyCode::Char(' ');
                    return Some(Report::Hidden(question, key));
                }
                Held::No => break,
                Held::Full if stop.load(Ordering::Acquire) => return None,
                Held::Full => thread::sleep(Duration::from_millis(1)),
            }
        }
    }
    let answering = Answering::Key(key);
    Some(Report::Input(Input::ForQuestion(question, answering)))
}

/// The number of bytes waiting in the terminal's input queue, or `None` when
/// the descriptor cannot say.
fn queued(input: &impl AsRawFd) -> Option<nix::libc::c_int> {
    let mut queued: nix::libc::c_int = 0;
    // SAFETY: the descriptor is borrowed for the call and FIONREAD stores an
    // int in the live local it is given.
    let result =
        unsafe { nix::libc::ioctl(input.as_raw_fd(), nix::libc::FIONREAD as _, &mut queued) };
    (result != -1).then_some(queued)
}

/// Whether a poll result means a read will return at once.
///
/// It will when bytes are queued, or when the terminal hung up or failed,
/// so the read reports the end or the error. A macOS tty can report POLLIN
/// with an empty queue; reading then blocks until the next key, and the
/// reader stops checking the terminal size. A queue length the descriptor
/// cannot report is trusted to the poll result.
fn worth_reading(revents: PollFlags, queued: Option<nix::libc::c_int>) -> bool {
    revents.intersects(PollFlags::POLLHUP | PollFlags::POLLERR | PollFlags::POLLNVAL)
        || (revents.contains(PollFlags::POLLIN) && queued.is_none_or(|queued| queued > 0))
}

/// How long the reader waits for input at once, in milliseconds. It looks for a new size
/// of the terminal in between.
const WAIT: u16 = 20;

/// Poll stdin and terminal geometry without consuming capability replies elsewhere.
///
/// `baseline` is the size the runtime used for its first layout. Any later
/// difference, including one that happened before this reader started, is
/// reported as [`Input::Resize`].
fn read_terminal(
    mut input: impl Read + AsFd + AsRawFd,
    explicit_tty: bool,
    baseline: (u16, u16),
    mut parser: Parser,
    sender: &SyncSender<io::Result<Report>>,
    stop: &AtomicBool,
) -> io::Result<()> {
    let mut bytes = [0; 8192];
    let geometry = |input: &_| {
        if explicit_tty {
            crate::terminal::size_of(input)
        } else {
            crossterm::terminal::size()
        }
    };
    // Compare against the size the runtime laid out with, not a fresh read:
    // a resize between that read and this thread starting must still be sent.
    let mut size = baseline;
    let mut last = Instant::now();
    while !stop.load(Ordering::Acquire) {
        parser.reclaim();
        let next = geometry(&input)?;
        if next != size {
            size = next;
            let resize = Input::Resize(size.0, size.1);
            if !send_input(sender, resize, &parser.vault, stop) {
                break;
            }
        }
        let since = Instant::now();
        let ready = {
            let mut fds = [PollFd::new(input.as_fd(), PollFlags::POLLIN)];
            match poll(&mut fds, WAIT) {
                Ok(0) => false,
                Ok(_) => {
                    let revents = fds[0].revents().unwrap_or(PollFlags::empty());
                    if worth_reading(revents, queued(&input)) {
                        true
                    } else {
                        // Readiness with nothing queued: a read could block
                        // until the next key and stop the size checks.
                        thread::sleep(Duration::from_millis(5));
                        false
                    }
                }
                Err(nix::errno::Errno::EINTR) => continue,
                Err(error) => return Err(error.into()),
            }
        };
        let count = if ready {
            match input.read(&mut bytes) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    // A controlling-tty alias can report readiness before its slave
                    // has bytes. Keep the independent Escape deadline running.
                    thread::sleep(Duration::from_millis(5));
                    None
                }
                result => Some(result?),
            }
        } else {
            None
        };
        // A time in which ede stood still is no pause of the user.
        let waited = since.elapsed().min(Duration::from_millis(WAIT.into()));
        parser.vault.pauses(waited);
        let Some(count) = count else {
            if last.elapsed() >= Duration::from_millis(40) {
                for event in parser.expire() {
                    if !send_input(sender, event, &parser.vault, stop) {
                        return Ok(());
                    }
                }
            }
            continue;
        };
        if count == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Terminal input closed",
            ));
        }
        last = Instant::now();
        let bytes = &mut bytes[..count];
        let is_sent = bytes.iter().all(|byte| {
            let mut events = parser.push(*byte).into_iter();
            events.all(|event| send_input(sender, event, &parser.vault, stop))
        });
        // A part of a password can be among them.
        wipe(bytes);
        if !is_sent {
            return Ok(());
        }
    }
    Ok(())
}
/// Paste state keeps only a fixed chunk, a possible terminator prefix, and a disk file.
struct Paste {
    /// The file for it has not been asked for yet (see [`Parser::stage`]).
    waiting: bool,
    spool: Option<Spool>,
    buffer: Vec<u8>,
    prefix: Vec<u8>,
    cancel: Cancellation,
    error: Option<String>,
}
/// What ends a bracketed paste.
const PASTE_END: &[u8] = b"\x1b[201~";

/// Take the next byte of a paste. `prefix` holds the last bytes while they can
/// be the start of [`PASTE_END`]; the others go to `store`. Returns whether the
/// paste is complete.
fn paste_byte(prefix: &mut Vec<u8>, byte: u8, mut store: impl FnMut(u8)) -> bool {
    prefix.push(byte);
    while !PASTE_END.starts_with(prefix) {
        store(prefix.remove(0));
    }
    prefix == PASTE_END
}

/// A paste into a question of `ssh`. It may be a password, so none of it goes
/// to a file, and its bytes are overwritten here.
struct SecretPaste {
    /// The question that it was for when it began.
    question: u64,
    /// Holds the longest answer and the line break that a copied line ends
    /// with. It never grows, so that no copy of it stays behind.
    text: Vec<u8>,
    prefix: Vec<u8>,
    is_too_long: bool,
}

impl SecretPaste {
    const LIMIT: usize = secret::BYTES + 2;

    fn new(question: u64) -> Self {
        Self {
            question,
            text: Vec::with_capacity(Self::LIMIT),
            prefix: Vec::with_capacity(PASTE_END.len()),
            is_too_long: false,
        }
    }

    /// Take a byte, and tell whether it was the last one.
    fn push(&mut self, byte: u8) -> bool {
        let Self {
            text, is_too_long, ..
        } = self;
        paste_byte(&mut self.prefix, byte, |byte| {
            if text.len() < Self::LIMIT {
                text.push(byte);
            } else {
                *is_too_long = true;
            }
        })
    }

    fn finish(self, vault: &Vault) -> Input {
        let answering = match self.answer(vault) {
            Ok(secret) => Answering::Paste(Arc::new(secret)),
            Err(reason) => Answering::Rejected(format!("Paste rejected: {reason}")),
        };
        Input::ForQuestion(self.question, answering)
    }

    /// The text as an answer, or why it is none.
    fn answer(&self, vault: &Vault) -> Result<Secret, String> {
        let is_break = |byte: &u8| matches!(byte, b'\r' | b'\n');
        let end = self.text.iter().rposition(|byte| !is_break(byte));
        let text = &self.text[..end.map_or(0, |last| last + 1)];
        if self.is_too_long || text.len() > secret::BYTES {
            return Err(format!(
                "an answer has at most {} bytes",
                crate::text::grouped(secret::BYTES as u64)
            ));
        }
        let Ok(text) = str::from_utf8(text) else {
            return Err("not UTF-8 text".into());
        };
        if text.chars().any(char::is_control) {
            return Err("it has a line break or another control character".into());
        }
        let Some(mut secret) = vault.secret() else {
            return Err("no memory for it".into());
        };
        secret.push(text);
        Ok(secret)
    }
}

impl Drop for SecretPaste {
    fn drop(&mut self) {
        wipe(&mut self.text);
        wipe(&mut self.prefix);
    }
}

/// Introducers (after ESC) of terminal string replies: OSC, DCS, APC and
/// PM. Their payload runs to BEL or ST (`ESC \\`) and is never input.
const STRING_INTRODUCERS: &[u8] = b"]P_^";

/// The longest terminal string reply kept; a longer one is dropped whole.
const STRING_LIMIT: usize = 4 << 10;

/// Incremental VT parser. Escape sequences are bounded to 128 bytes, and
/// terminal string replies to [`STRING_LIMIT`].
struct Parser {
    /// Where pastes are staged.
    folder: WorkingFolder,
    /// Where they go instead while they are for a question of `ssh`.
    vault: Vault,
    /// Set when the reader should end, also while a paste waits for `folder`.
    stop: Arc<AtomicBool>,
    pending: Vec<u8>,
    /// A string reply longer than [`STRING_LIMIT`] is being skipped to its
    /// terminator; the last byte seen was ESC when `Some(true)`.
    skipping: Option<bool>,
    /// An escape sequence longer than the 128-byte bound is being dropped:
    /// its parameter and intermediate bytes (0x20..=0x3F) up to and
    /// including its final byte (0x40..=0x7E), so none of its tail is typed.
    /// Any other byte (a control byte, ESC, DEL or UTF-8 text) ends the
    /// discard and is decoded, and so does input going quiet.
    discarding: bool,
    paste: Option<Paste>,
    secret: Option<SecretPaste>,
    /// Keep the last file owned by this I/O thread until every consumer releases it.
    /// This also limits completed terminal pastes independently of event-channel capacity.
    outstanding: Option<Arc<Spool>>,
    clicks: Clicks,
}
impl Parser {
    /// A parser at the start of input.
    fn new(folder: WorkingFolder, vault: Vault, stop: Arc<AtomicBool>) -> Self {
        Self {
            folder,
            vault,
            stop,
            pending: Vec::new(),
            skipping: None,
            discarding: false,
            paste: None,
            secret: None,
            outstanding: None,
            clicks: Clicks::default(),
        }
    }

    /// Create the file for a paste that has just started, once the folder for
    /// it is known. This is done with the first byte after the start, so that
    /// the start itself is reported at once: the paste goes to what is on
    /// screen then.
    fn stage(&mut self) {
        let Some(paste) = &mut self.paste else { return };
        if !std::mem::take(&mut paste.waiting) {
            return;
        }
        let stopped = || self.stop.load(Ordering::Acquire);
        match self.folder.wait(stopped).and_then(Spool::new) {
            Ok(spool) => paste.spool = Some(spool),
            Err(error) => paste.error = Some(error.to_string()),
        }
    }

    /// Close completed spools here, so a rejected/dismissed UI event never closes a large file.
    fn reclaim(&mut self) {
        if let Some(paste) = &mut self.paste
            && paste.cancel.is_cancelled()
        {
            paste.spool = None;
            paste.buffer.clear();
        }
        if self
            .outstanding
            .as_ref()
            .is_some_and(|spool| Arc::strong_count(spool) == 1)
        {
            self.outstanding = None;
        }
    }
    /// Resolve a lone Escape or an unfinished string reply (typed Alt keys);
    /// retain bounded partial CSI replies across slow transport gaps.
    fn expire(&mut self) -> Vec<Input> {
        self.reclaim();
        // A terminal sends a sequence in one burst, so a discard still open
        // when input goes quiet has ended; what follows is typed.
        self.discarding = false;
        if self.paste.is_none() && self.pending == b"\x1b" {
            self.pending.clear();
            return vec![Input::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))];
        }
        // A terminal sends a string reply in one burst. One left unfinished
        // when input goes quiet was typed: Alt+] (or Alt+P, Alt+_, Alt+^)
        // and whatever followed it, which is replayed as keys.
        self.skipping = None;
        if self.paste.is_none() && self.in_string() {
            let mut events = self.replay_string();
            events.extend(self.expire());
            return events;
        }
        vec![]
    }

    /// Whether `pending` holds the start of a terminal string reply.
    fn in_string(&self) -> bool {
        self.pending.len() >= 2
            && self.pending[0] == 0x1b
            && STRING_INTRODUCERS.contains(&self.pending[1])
    }

    /// Replay an unfinished string as the keys that were typed: Alt plus
    /// its introducer, then each byte after it. A trailing ESC stays
    /// pending as the start of the next key.
    fn replay_string(&mut self) -> Vec<Input> {
        let mut typed = std::mem::take(&mut self.pending);
        let escape = typed.len() > 2 && typed.last() == Some(&0x1b);
        if escape {
            typed.pop();
        }
        let mut events = vec![Input::Key(KeyEvent::new(
            KeyCode::Char(char::from(typed[1])),
            KeyModifiers::ALT,
        ))];
        for byte in &typed[2..] {
            events.extend(self.push(*byte));
        }
        if escape {
            events.extend(self.push(0x1b));
        }
        events
    }

    /// Consume a byte of a terminal string reply (OSC, DCS, APC, PM), if
    /// one is in progress. Returns `None` when the byte is not part of one.
    /// The reply ends at BEL or ST and produces nothing. Another control
    /// byte, or ESC not followed by `\\`, shows it was typed: its keys are
    /// replayed and the byte is decoded as usual.
    fn string_byte(&mut self, byte: u8) -> Option<Vec<Input>> {
        if let Some(escaped) = self.skipping {
            match (escaped, byte) {
                (_, 0x07) | (true, b'\\') => self.skipping = None,
                (true, _) => {
                    // An Escape that does not start ST ends the skipped
                    // string and starts the next sequence (a paste, a key).
                    self.skipping = None;
                    let mut events = self.push(0x1b);
                    events.extend(self.push(byte));
                    return Some(events);
                }
                (_, 0x1b) => self.skipping = Some(true),
                (_, byte) if byte < 0x20 => {
                    self.skipping = None;
                    return None;
                }
                _ => self.skipping = Some(false),
            }
            return Some(vec![]);
        }
        if !self.in_string() {
            return None;
        }
        let escaped = self.pending.last() == Some(&0x1b) && self.pending.len() > 2;
        match byte {
            0x07 => self.pending.clear(),
            b'\\' if escaped => self.pending.clear(),
            0x1b => self.pending.push(byte),
            _ if escaped => {
                // Not ST, so not a reply: replay what was typed, and this
                // ESC starts the next key.
                let mut events = self.replay_string();
                events.extend(self.push(byte));
                return Some(events);
            }
            byte if byte < 0x20 => {
                // A control key cuts a typed "reply" short: replay its keys
                // first, then decode the control key as usual.
                let mut events = self.replay_string();
                events.extend(self.push(byte));
                return Some(events);
            }
            _ if self.pending.len() >= STRING_LIMIT => {
                self.pending.clear();
                self.skipping = Some(false);
            }
            _ => self.pending.push(byte),
        }
        Some(vec![])
    }
    /// Consume one byte; bracketed paste is staged before any String is constructed.
    fn push(&mut self, byte: u8) -> Vec<Input> {
        self.stage();
        if let Some(paste) = &mut self.secret {
            return if paste.push(byte) {
                let paste = self.secret.take().expect("paste ending");
                vec![paste.finish(&self.vault)]
            } else {
                vec![]
            };
        }
        if let Some(paste) = &mut self.paste {
            let mut prefix = std::mem::take(&mut paste.prefix);
            let is_complete = paste_byte(&mut prefix, byte, |payload| {
                if paste.spool.is_some() {
                    paste.buffer.push(payload);
                }
                if paste.buffer.len() == 64 << 10 {
                    paste.flush();
                }
            });
            paste.prefix = prefix;
            if is_complete {
                paste.flush();
                let paste = self.paste.take().expect("paste ending");
                return if paste.cancel.is_cancelled() {
                    vec![Input::Notice("Paste cancelled".into())]
                } else if let Some(error) = paste.error {
                    vec![Input::PasteRejected(error)]
                } else {
                    let spool = Arc::new(paste.spool.expect("staged paste"));
                    self.outstanding = Some(spool.clone());
                    vec![Input::Paste(spool)]
                };
            }
            return vec![];
        }
        if let Some(events) = self.string_byte(byte) {
            return events;
        }
        if self.discarding {
            match byte {
                0x20..=0x3f => return vec![],
                0x40..=0x7e => {
                    self.discarding = false;
                    return vec![];
                }
                _ => self.discarding = false,
            }
        }
        if self.pending == b"\x1b" && byte == 0x1b {
            // Two Escapes are two cancels, rather than an unbound Alt+Escape.
            return vec![Input::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))];
        }
        if !self.pending.is_empty() && self.pending[0] != 0x1b && byte & 0xc0 != 0x80 {
            // Discard a truncated UTF-8 scalar, then decode the fresh key. An
            // invalid prefix must not swallow the user's next printable/quit key.
            self.pending.clear();
        }
        // Keep bounded CSI/SS3 replies across slow reads. A fresh control key can
        // interrupt an incomplete sequence, so malformed input cannot swallow quit.
        if self.pending.len() > 1 && self.pending[0] == 0x1b && byte < 0x20 {
            self.pending.clear();
        }
        self.pending.push(byte);
        if self.pending == b"\x1b[200~" {
            self.pending.clear();
            self.reclaim();
            if let Some(question) = self.vault.question_of_paste() {
                self.secret = Some(SecretPaste::new(question));
                return vec![];
            }
            let cancel = Cancellation::default();
            let busy = self.outstanding.is_some();
            let error = busy.then(|| {
                "Busy: previous terminal paste is still pending; paste rejected".to_owned()
            });
            self.paste = Some(Paste {
                waiting: !busy,
                spool: None,
                buffer: Vec::with_capacity(64 << 10),
                prefix: Vec::with_capacity(6),
                cancel: cancel.clone(),
                error,
            });
            return vec![Input::PasteStarted(cancel)];
        }
        if self.pending.len() > 128 {
            self.pending.clear();
            let mut events = vec![Input::Notice("Unsupported terminal sequence".into())];
            match byte {
                // Drop the rest of the sequence too.
                0x20..=0x3f => self.discarding = true,
                // This byte ended the sequence.
                0x40..=0x7e => {}
                // DEL or text cannot continue the sequence: decode it.
                _ => events.extend(self.push(byte)),
            }
            return events;
        }
        let parsed = decode(&self.pending);
        match parsed {
            Decoded::More => vec![],
            Decoded::Ignore => {
                self.pending.clear();
                vec![]
            }
            Decoded::Input(input) => {
                wipe(&mut self.pending);
                self.pending.clear();
                let press = match &input {
                    Input::Pointer(report) => self.clicks.missing_press(report, Instant::now()),
                    _ => None,
                };
                press
                    .map(|(press, at)| Input::MissedPress(press, at))
                    .into_iter()
                    .chain([input])
                    .collect()
            }
        }
    }
}
/// The latest clicks, to make up for a press that the terminal leaves out.
///
/// VTE on GTK 4 (Ptyxis, GNOME Console) counts quick clicks within a few
/// pixels of the first one, and reports the press of three at most. Of every
/// further one just the release arrives, so a button would react to three
/// quick clicks and no more.
#[derive(Default)]
struct Clicks {
    /// The latest presses that were reported, up to three of one button, each
    /// quickly after the one before, and how long they held it down.
    presses: VecDeque<(MouseEvent, Option<Duration>)>,
    /// When the button went down last. For a press that was left out, this is
    /// when that became known.
    at: Option<Instant>,
    /// The button is down.
    held: bool,
    /// The cell of the latest report.
    cell: (u16, u16),
}

impl Clicks {
    /// Follow a mouse report. Returns the press that belongs before it when a
    /// release, or a move with the button down, shows that one was left out,
    /// and when the button went down if it was held like the clicks before.
    fn missing_press(
        &mut self,
        report: &MouseEvent,
        now: Instant,
    ) -> Option<(MouseEvent, Instant)> {
        let cell = (report.column, report.row);
        let before = std::mem::replace(&mut self.cell, cell);
        let since = self.at.map(|at| now.duration_since(at));
        let quick = since.is_some_and(|since| since < QUICK_CLICK);
        let (button, dragged) = match report.kind {
            MouseEventKind::Down(_) => {
                let last = self.presses.back();
                if !quick || last.is_some_and(|(last, _)| last.kind != report.kind) {
                    self.presses.clear();
                }
                self.presses.push_back((*report, None));
                if self.presses.len() > 3 {
                    self.presses.pop_front();
                }
                self.at = Some(now);
                self.held = true;
                return None;
            }
            MouseEventKind::Up(button) => (button, false),
            MouseEventKind::Drag(button) => (button, true),
            _ => return None,
        };
        let kind = MouseEventKind::Down(button);
        let (first, _) = *self
            .presses
            .front()
            .filter(|(first, _)| first.kind == kind)?;
        let held = std::mem::replace(&mut self.held, dragged);
        if !dragged && let Some((_, hold @ None)) = self.presses.back_mut() {
            *hold = since;
        }
        if held || !quick || self.presses.len() < 3 {
            return None;
        }
        // The pointer left the cell of the press with the button down, or not
        // at all. A cell is wider than the few pixels that the terminal allows.
        let (column, row) = if dragged { before } else { cell };
        let near = |x: u16, y: u16| first.column.abs_diff(x) <= 1 && first.row.abs_diff(y) <= 1;
        let mut others = self.presses.iter();
        if !near(column, row) || !others.all(|(press, _)| near(press.column, press.row)) {
            return None;
        }
        self.at = Some(now);
        let press = MouseEvent {
            kind,
            column,
            row,
            modifiers: report.modifiers,
        };
        // The longest is the safest guess: what came up after the press is to
        // be spared.
        let hold = self.presses.iter().filter_map(|(_, hold)| *hold).max();
        Some((press, now - hold.unwrap_or_default()))
    }
}
impl Paste {
    /// Flush a fixed chunk; after failure/cancellation drain to the terminator without storing.
    fn flush(&mut self) {
        if self.cancel.is_cancelled() {
            self.spool = None;
        }
        if let Some(spool) = &mut self.spool
            && let Err(error) = spool.append(&self.buffer)
        {
            self.error = Some(error.to_string());
            self.spool = None;
        }
        self.buffer.clear();
    }
}
/// Partial, ignored protocol response, or one normalized input event.
enum Decoded {
    More,
    Ignore,
    Input(Input),
}
/// Retain decoded keys and their delivery kind for context-aware UI dispatch.
fn key(code: KeyCode, modifiers: KeyModifiers, kind: KeyEventKind) -> Decoded {
    Decoded::Input(Input::Key(KeyEvent::new_with_kind(code, modifiers, kind)))
}
/// Parse xterm/Kitty modifiers (protocol value is bitset + one).
fn modifiers(value: u32) -> KeyModifiers {
    let value = value.saturating_sub(1);
    let mut result = KeyModifiers::NONE;
    for (bit, modifier) in [
        (1, KeyModifiers::SHIFT),
        (2, KeyModifiers::ALT),
        (4, KeyModifiers::CONTROL),
        (8, KeyModifiers::SUPER),
        (16, KeyModifiers::HYPER),
        (32, KeyModifiers::META),
    ] {
        if value & bit != 0 {
            result |= modifier;
        }
    }
    result
}
/// Decode mouse flags once for SGR, urxvt and legacy X10 reporting.
fn mouse(b: u16, column: u16, row: u16, released: bool) -> Decoded {
    if b & !127 != 0 {
        return Decoded::Ignore;
    }
    let mut mods = KeyModifiers::NONE;
    if b & 4 != 0 {
        mods |= KeyModifiers::SHIFT;
    }
    if b & 8 != 0 {
        mods |= KeyModifiers::ALT;
    }
    if b & 16 != 0 {
        mods |= KeyModifiers::CONTROL;
    }
    let button = match b & 3 {
        0 => MouseButton::Left,
        1 => MouseButton::Middle,
        _ => MouseButton::Right,
    };
    let kind = if b & 64 != 0 {
        match b & 3 {
            0 => MouseEventKind::ScrollUp,
            1 => MouseEventKind::ScrollDown,
            2 => MouseEventKind::ScrollLeft,
            _ => MouseEventKind::ScrollRight,
        }
    } else if released {
        MouseEventKind::Up(button)
    } else if b & 32 != 0 {
        if b & 3 == 3 {
            MouseEventKind::Moved
        } else {
            MouseEventKind::Drag(button)
        }
    } else {
        MouseEventKind::Down(button)
    };
    Decoded::Input(Input::Pointer(MouseEvent {
        kind,
        column,
        row,
        modifiers: mods,
    }))
}
/// Decode bounded legacy VT, SGR mouse, CSI-u and capability replies.
fn decode(bytes: &[u8]) -> Decoded {
    let press = KeyEventKind::Press;
    if bytes[0] != 0x1b {
        let code = match bytes[0] {
            // Legacy Ctrl+Space is NUL, not a printable space.
            0 => return key(KeyCode::Char(' '), KeyModifiers::CONTROL, press),
            9 => KeyCode::Tab,
            10 | 13 => KeyCode::Enter,
            127 => KeyCode::Backspace,
            1..=26 => {
                return key(
                    KeyCode::Char((bytes[0] + b'a' - 1) as char),
                    KeyModifiers::CONTROL,
                    press,
                );
            }
            _ => match std::str::from_utf8(bytes) {
                Ok(text) => match text.chars().next() {
                    Some(ch) => KeyCode::Char(ch),
                    None => return Decoded::Ignore,
                },
                Err(error) if error.error_len().is_none() => return Decoded::More,
                Err(_) => return Decoded::Ignore,
            },
        };
        return key(code, KeyModifiers::NONE, press);
    }
    if bytes.len() == 1 {
        return Decoded::More;
    }
    if bytes.len() == 2 && STRING_INTRODUCERS.contains(&bytes[1]) {
        // A terminal string reply, or Alt+] alone (see `Parser::expire`).
        return Decoded::More;
    }
    if bytes[1] != b'[' && bytes[1] != b'O' {
        return match std::str::from_utf8(&bytes[1..]) {
            Ok(text) => key(
                KeyCode::Char(text.chars().next().unwrap_or(' ')),
                KeyModifiers::ALT,
                press,
            ),
            Err(error) if error.error_len().is_none() => Decoded::More,
            Err(_) => Decoded::Ignore,
        };
    }
    if bytes.starts_with(b"\x1b[M") {
        if bytes.len() < 6 {
            return Decoded::More;
        }
        let flags = bytes[3].saturating_sub(32) as u16;
        let released = flags & 3 == 3 && flags & 96 == 0;
        return mouse(
            if released { flags & !3 } else { flags },
            bytes[4].saturating_sub(33) as u16,
            bytes[5].saturating_sub(33) as u16,
            released,
        );
    }
    if bytes.len() < 3 || !(0x40..=0x7e).contains(bytes.last().expect("nonempty")) {
        return Decoded::More;
    }
    let final_byte = *bytes.last().expect("nonempty");
    let body = match std::str::from_utf8(&bytes[2..bytes.len() - 1]) {
        Ok(body) => body,
        Err(_) => return Decoded::Ignore,
    };
    if body.starts_with('?') {
        return if final_byte == b'u' {
            Decoded::Input(Input::KeyboardSupported)
        } else {
            Decoded::Ignore
        };
    }
    if let Some(body) = body.strip_prefix('<') {
        if !matches!(final_byte, b'M' | b'm') {
            return Decoded::Ignore;
        }
        let Ok(values) = body
            .split(';')
            .map(str::parse::<u16>)
            .collect::<Result<Vec<_>, _>>()
        else {
            return Decoded::Ignore;
        };
        if values.len() != 3 {
            return Decoded::Ignore;
        }
        return mouse(
            values[0],
            values[1].saturating_sub(1),
            values[2].saturating_sub(1),
            final_byte == b'm',
        );
    }
    if final_byte == b'M' && body.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        let Ok(values) = body
            .split(';')
            .map(str::parse::<u16>)
            .collect::<Result<Vec<_>, _>>()
        else {
            return Decoded::Ignore;
        };
        if values.len() != 3 {
            return Decoded::Ignore;
        }
        let flags = values[0].saturating_sub(32);
        let released = flags & 3 == 3 && flags & 96 == 0;
        return mouse(
            if released { flags & !3 } else { flags },
            values[1].saturating_sub(1),
            values[2].saturating_sub(1),
            released,
        );
    }
    if final_byte == b'I' {
        return Decoded::Input(Input::FocusGained);
    }
    if final_byte == b'O' && bytes[1] == b'[' {
        return Decoded::Input(Input::FocusLost);
    }
    let fields: Vec<&str> = body.split(';').collect();
    let first = fields
        .first()
        .and_then(|v| v.split(':').next())
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(1);
    let mut mods = fields
        .get(1)
        .and_then(|v| v.split(':').next())
        .and_then(|v| v.parse().ok())
        .map(modifiers)
        .unwrap_or(KeyModifiers::NONE);
    let kind = match fields.get(1).and_then(|v| v.split(':').nth(1)) {
        Some("2") => KeyEventKind::Repeat,
        Some("3") => KeyEventKind::Release,
        _ => press,
    };
    let code = match final_byte {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'H' => KeyCode::Home,
        b'F' => KeyCode::End,
        b'P' => KeyCode::F(1),
        b'Q' => KeyCode::F(2),
        b'R' => KeyCode::F(3),
        b'S' => KeyCode::F(4),
        b'Z' => {
            mods |= KeyModifiers::SHIFT;
            KeyCode::BackTab
        }
        b'~' => match first {
            1 | 7 => KeyCode::Home,
            3 => KeyCode::Delete,
            4 | 8 => KeyCode::End,
            5 => KeyCode::PageUp,
            6 => KeyCode::PageDown,
            11..=15 => KeyCode::F((first - 10) as u8),
            17..=21 => KeyCode::F((first - 11) as u8),
            23..=24 => KeyCode::F((first - 12) as u8),
            // F13 to F20, which no action can be bound to. Terminal.app on
            // macOS sends them for Shift+F5 to Shift+F12. The Linux console
            // and rxvt mean other keys with Shift, which are taken for these.
            25 | 26 | 28 | 29 | 31..=34 => {
                mods |= KeyModifiers::SHIFT;
                KeyCode::F(match first {
                    25 | 26 => first - 20,
                    28 | 29 => first - 21,
                    _ => first - 22,
                } as u8)
            }
            _ => return Decoded::Ignore,
        },
        b'u' => match first {
            27 | 57344 => KeyCode::Esc,
            13 | 57345 => KeyCode::Enter,
            9 | 57346 if mods.contains(KeyModifiers::SHIFT) => KeyCode::BackTab,
            9 | 57346 => KeyCode::Tab,
            127 | 57347 => KeyCode::Backspace,
            57349 => KeyCode::Delete,
            57350 => KeyCode::Left,
            57351 => KeyCode::Right,
            57352 => KeyCode::Up,
            57353 => KeyCode::Down,
            57354 => KeyCode::PageUp,
            57355 => KeyCode::PageDown,
            57356 => KeyCode::Home,
            57357 => KeyCode::End,
            57364..=57398 => KeyCode::F((first - 57363) as u8),
            // This range denotes functional keys, never literal private-use text.
            // Ignore unsupported keys such as lock/modifier/media keys safely.
            57344..=63743 => return Decoded::Ignore,
            _ => match char::from_u32(first) {
                Some(ch) => KeyCode::Char(ch),
                None => return Decoded::Ignore,
            },
        },
        _ => return Decoded::Ignore,
    };
    let code = if final_byte == b'u' && mods == KeyModifiers::SHIFT {
        fields
            .first()
            .and_then(|v| v.split(':').nth(1))
            .and_then(|v| v.parse::<u32>().ok())
            .and_then(char::from_u32)
            .map_or(code, KeyCode::Char)
    } else {
        code
    };
    key(code, mods, kind)
}

/// The reader without a terminal, for tests of what ede makes of its reports.
#[cfg(test)]
pub(crate) struct Typist {
    parser: Parser,
    sender: SyncSender<io::Result<Report>>,
    inbox: Receiver<io::Result<Report>>,
}

#[cfg(test)]
impl Typist {
    pub(crate) fn new(vault: Vault) -> Self {
        let (sender, inbox) = mpsc::sync_channel(256);
        Self {
            parser: Parser::new(WorkingFolder::temporary(), vault, Arc::default()),
            sender,
            inbox,
        }
    }

    /// The user types or pastes this. ede takes it later.
    pub(crate) fn sends(&mut self, bytes: &[u8]) {
        let stop = AtomicBool::new(false);
        for byte in bytes.iter().map(Some).chain([None]) {
            let events = match byte {
                Some(byte) => self.parser.push(*byte),
                // Nothing follows at once.
                None => self.parser.expire(),
            };
            for event in events {
                assert!(send_input(&self.sender, event, &self.parser.vault, &stop));
            }
        }
    }

    /// The user types and pastes nothing for so long.
    pub(crate) fn pauses(&self, time: Duration) {
        self.parser.vault.pauses(time);
    }

    /// What ede takes next.
    pub(crate) fn next(&self) -> Option<Input> {
        let report = self.inbox.try_recv().ok()?;
        report.unwrap().open(&self.parser.vault)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssh::secret::{PAUSE, Typing};

    impl Default for Parser {
        /// A parser that can stage pastes at once, in the system's temporary
        /// folder.
        fn default() -> Self {
            Self::new(
                WorkingFolder::temporary(),
                Vault::for_tests(true),
                Arc::default(),
            )
        }
    }

    /// Run the reader on a PTY of `actual` size with the runtime's `baseline`
    /// and return what it reports first, if anything within `wait`.
    fn first_report(
        actual: (u16, u16),
        baseline: (u16, u16),
        wait: Duration,
    ) -> Option<io::Result<Input>> {
        use nix::pty::{Winsize, openpty};
        let pty = openpty(
            Some(&Winsize {
                ws_row: actual.1,
                ws_col: actual.0,
                ws_xpixel: 0,
                ws_ypixel: 0,
            }),
            None,
        )
        .unwrap();
        let tty = File::from(pty.slave);
        let (sender, inbox) = mpsc::sync_channel(8);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let parser = Parser::default();
        let vault = parser.vault.clone();
        let reader =
            thread::spawn(move || read_terminal(tty, true, baseline, parser, &sender, &stopping));
        let report = inbox.recv_timeout(wait).ok();
        let report = report.map(|report| report.map(|report| report.open(&vault).unwrap()));
        stop.store(true, Ordering::Release);
        reader.join().unwrap().unwrap();
        drop(pty.master);
        report
    }

    /// What is typed as an answer for `ssh` is never in the queue itself, which is
    /// ordinary memory. ede gets it in its place all the same.
    #[test]
    fn a_typed_secret_is_not_in_the_queue() {
        let vault = Vault::for_tests(true);
        let _secret = vault.secret().unwrap();
        let (sender, inbox) = mpsc::sync_channel(8);
        let stop = AtomicBool::new(false);
        let press = |code, modifiers| Input::Key(KeyEvent::new(code, modifiers));
        let typed = [
            (KeyCode::Char('a'), KeyModifiers::NONE),
            (KeyCode::Backspace, KeyModifiers::NONE),
            (KeyCode::Char('ß'), KeyModifiers::NONE),
            (KeyCode::Char('Q'), KeyModifiers::SHIFT),
            (KeyCode::Esc, KeyModifiers::NONE),
        ];
        // No question, one that is open, and one that has closed by itself, with and
        // without another one that is open by then.
        for (is_open, is_left, is_next) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (false, true, true),
        ] {
            let mut typing = (is_open || is_left).then(|| vault.typing());
            let question = typing.as_ref().map(Typing::question);
            if is_left {
                typing.take().unwrap().leave();
                typing = is_next.then(|| vault.typing());
            }
            let open = typing.as_ref().map(Typing::question);
            for (code, modifiers) in typed {
                assert!(send_input(&sender, press(code, modifiers), &vault, &stop));
            }
            drop(typing);
            for (code, modifiers) in typed {
                let report = inbox.recv().unwrap().unwrap();
                let hidden =
                    matches!(&report, Report::Hidden(_, key) if key.code == KeyCode::Char(' '));
                let is_secret = question.is_some() && matches!(code, KeyCode::Char(_));
                assert_eq!(hidden, is_secret);
                let input = report.open(&vault).unwrap();
                // Each key says which question it is for, also when that has closed.
                // Escape is for what is open.
                let (of, input) = match input {
                    Input::ForQuestion(question, input) => (Some(question), input.into()),
                    input => (None, input),
                };
                let is_escape = code == KeyCode::Esc;
                assert_eq!(of, if is_escape { open } else { question });
                let Input::Key(key) = input else {
                    panic!("no key");
                };
                assert_eq!((key.code, key.modifiers), (code, modifiers));
            }
            assert!(vault.is_wiped());
            vault.pauses(PAUSE);
        }
    }

    /// A terminal that says what the reader left in its buffer.
    struct Watched {
        tty: File,
        was_wiped: Arc<AtomicBool>,
        /// The program is stopped for a while, just before it reads the next time.
        stops: Arc<AtomicBool>,
    }

    impl Read for Watched {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if buffer.iter().any(|byte| *byte != 0) {
                self.was_wiped.store(false, Ordering::Release);
            }
            if self.stops.swap(false, Ordering::AcqRel) {
                thread::sleep(PAUSE * 3 / 2);
            }
            self.tty.read(buffer)
        }
    }

    impl AsFd for Watched {
        fn as_fd(&self) -> std::os::fd::BorrowedFd<'_> {
            self.tty.as_fd()
        }
    }

    impl AsRawFd for Watched {
        fn as_raw_fd(&self) -> std::os::fd::RawFd {
            self.tty.as_raw_fd()
        }
    }

    /// A question has closed by itself. What the user types goes on being for it until
    /// they pause, which the reader alone can tell: what ede itself takes time for is no
    /// pause, and the pointer moves while the user types nothing.
    #[test]
    fn the_reader_knows_when_the_user_pauses() {
        use nix::{
            pty::{Winsize, openpty},
            sys::termios::{SetArg, cfmakeraw, tcgetattr, tcsetattr},
        };
        use std::io::Write;
        let size = Winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let pty = openpty(Some(&size), None).unwrap();
        let mut modes = tcgetattr(&pty.slave).unwrap();
        cfmakeraw(&mut modes);
        tcsetattr(&pty.slave, SetArg::TCSANOW, &modes).unwrap();
        let mut keyboard = File::from(pty.master);
        let was_wiped = Arc::new(AtomicBool::new(true));
        let stops = Arc::new(AtomicBool::new(false));
        let tty = Watched {
            tty: File::from(pty.slave),
            was_wiped: was_wiped.clone(),
            stops: stops.clone(),
        };
        // A short queue, so that the reader has to wait for ede.
        let (sender, inbox) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let parser = Parser::default();
        let vault = parser.vault.clone();
        let reader =
            thread::spawn(move || read_terminal(tty, true, (80, 24), parser, &sender, &stopping));
        let _secret = vault.secret().unwrap();
        let typing = vault.typing();
        let question = typing.question();
        typing.leave();

        let most = PAUSE * 2 / 3;
        // What comes next that is no report of the mouse.
        let next = || {
            loop {
                let report = inbox.recv_timeout(Duration::from_secs(10)).unwrap();
                match report.unwrap().open(&vault).unwrap() {
                    Input::Pointer(_) => {}
                    Input::ForQuestion(of, input) => match input.into() {
                        Input::Key(key) => break (Some(of), key.code),
                        other => panic!("{other:?}"),
                    },
                    Input::Key(key) => break (None, key.code),
                    other => panic!("{other:?}"),
                }
            }
        };
        for ch in ['a', 'b'] {
            thread::sleep(most);
            keyboard.write_all(&[ch as u8]).unwrap();
            assert_eq!(next(), (Some(question), KeyCode::Char(ch)));
        }
        // ede takes nothing for a while.
        keyboard.write_all(b"cdef").unwrap();
        thread::sleep(PAUSE * 3 / 2);
        for ch in ['c', 'd', 'e', 'f'] {
            assert_eq!(next(), (Some(question), KeyCode::Char(ch)));
        }
        // ede itself stands still for a while, as after Ctrl+Z.
        stops.store(true, Ordering::Release);
        keyboard.write_all(b"g").unwrap();
        assert_eq!(next(), (Some(question), KeyCode::Char('g')));
        let begin = Instant::now();
        while begin.elapsed() < PAUSE * 3 / 2 {
            keyboard.write_all(b"\x1b[<35;10;5M").unwrap();
            while let Ok(report) = inbox.recv_timeout(Duration::from_millis(5)) {
                assert!(matches!(
                    report.unwrap().open(&vault),
                    Some(Input::Pointer(_))
                ));
            }
        }
        keyboard.write_all(b"h").unwrap();
        assert_eq!(next(), (None, KeyCode::Char('h')));
        assert!(was_wiped.load(Ordering::Acquire));
        stop.store(true, Ordering::Release);
        reader.join().unwrap().unwrap();
    }

    /// The reader reads only when the terminal holds bytes or has hung up.
    /// A readiness report with an empty queue, as a macOS tty can give,
    /// would otherwise block the read, and with it the size checks, until
    /// the next key: a resize would go unseen.
    #[test]
    fn the_reader_reads_only_queued_bytes_or_a_hangup() {
        assert!(worth_reading(PollFlags::POLLIN, Some(1)));
        assert!(!worth_reading(PollFlags::POLLIN, Some(0)));
        assert!(worth_reading(PollFlags::POLLIN, None));
        assert!(worth_reading(
            PollFlags::POLLIN | PollFlags::POLLHUP,
            Some(0)
        ));
        assert!(worth_reading(PollFlags::POLLHUP, Some(0)));
        assert!(worth_reading(PollFlags::POLLERR, Some(0)));
        assert!(worth_reading(PollFlags::POLLNVAL, Some(0)));
        assert!(!worth_reading(PollFlags::empty(), Some(1)));
    }

    /// A resize between the runtime's size read and the reader's start is
    /// reported; an unchanged size is not (startup resize race).
    #[test]
    fn reader_reports_a_resize_that_happened_before_it_started() {
        assert!(matches!(
            first_report((40, 8), (80, 24), crate::test_support::timeout()),
            Some(Ok(Input::Resize(40, 8)))
        ));
        assert!(
            first_report((80, 24), (80, 24), Duration::from_millis(100)).is_none(),
            "an unchanged size must not produce a startup resize"
        );
    }
    /// A paste can start before the profile is open. Its start is reported at
    /// once. Then the reader waits for the folder and loses nothing of the
    /// paste. If the profile cannot be opened, the paste is rejected; if the
    /// reader should stop, it does not wait on.
    #[test]
    fn a_paste_before_the_profile_is_open_waits_for_the_folder() {
        const PASTE: &[u8] = b"\x1b[200~early\x1b[201~a";
        let start = |folder: &WorkingFolder, stop: &Arc<AtomicBool>| {
            let mut parser = Parser::new(folder.clone(), Vault::for_tests(true), stop.clone());
            let (sender, started) = mpsc::channel();
            let reader = thread::spawn(move || {
                let (start, rest) = PASTE.split_at(6);
                let mut events = feed(&mut parser, start);
                sender.send(events.len()).unwrap();
                events.extend(feed(&mut parser, rest));
                events
            });
            // The start is reported at once, so that the paste goes to what
            // is on screen now, not to what is there once the folder is known.
            let reported = started.recv_timeout(Duration::from_secs(5));
            assert_eq!(reported, Ok(1), "the start waited for the folder");
            thread::sleep(Duration::from_millis(50));
            assert!(!reader.is_finished(), "staged without a folder");
            reader
        };
        let rejected = |events: &[Input]| {
            matches!(
                events,
                [Input::PasteStarted(_), Input::PasteRejected(_), Input::Key(key)]
                    if key.code == KeyCode::Char('a')
            )
        };
        let (folder, stop) = (WorkingFolder::default(), Arc::default());
        let reader = start(&folder, &stop);
        let directory = tempfile::tempdir().unwrap();
        folder.set(directory.path().to_owned());
        let events = reader.join().unwrap();
        let [Input::PasteStarted(_), Input::Paste(spool), Input::Key(_)] = events.as_slice() else {
            panic!("{events:?}");
        };
        let mut text = String::new();
        spool.reader().read_to_string(&mut text).unwrap();
        assert_eq!(text, "early");

        let (folder, stop) = (WorkingFolder::default(), Arc::default());
        let reader = start(&folder, &stop);
        folder.fail();
        assert!(rejected(&reader.join().unwrap()));

        let (folder, stop) = (WorkingFolder::default(), Arc::default());
        let reader = start(&folder, &stop);
        stop.store(true, Ordering::Release);
        assert!(rejected(&reader.join().unwrap()));

        // The folder it is given is the one it uses.
        let gone = WorkingFolder::at(directory.path().join("missing"));
        let mut parser = Parser::new(gone, Vault::for_tests(true), Arc::default());
        assert!(rejected(&feed(&mut parser, PASTE)));
    }

    /// While a question of `ssh` is open, a paste is no file: it goes from the
    /// parser's own buffer, which is overwritten, into the locked memory.
    #[test]
    fn a_paste_into_a_question_never_is_in_a_file() {
        let folder = tempfile::tempdir().unwrap();
        let vault = Vault::for_tests(true);
        let stop = Arc::default();
        let mut parser = Parser::new(
            WorkingFolder::at(folder.path().to_owned()),
            vault.clone(),
            stop,
        );
        let events = feed(&mut parser, b"\x1b[200~plain\x1b[201~");
        assert!(matches!(
            events.as_slice(),
            [Input::PasteStarted(_), Input::Paste(_)]
        ));
        drop(events);
        parser.expire();
        // From here on there is no place for a file.
        drop(folder);

        let typing = vault.typing();
        let pasted = |parser: &mut Parser, text: &[u8]| {
            let bytes = [b"\x1b[200~", text, b"\x1b[201~a"].concat();
            let mut events = feed(parser, &bytes);
            // What follows is a key again.
            assert!(
                matches!(events.pop(), Some(Input::Key(key)) if key.code == KeyCode::Char('a'))
            );
            assert_eq!(events.len(), 1, "{events:?}");
            assert!(parser.outstanding.is_none() && parser.paste.is_none());
            match events.remove(0) {
                Input::ForQuestion(1, Answering::Paste(secret)) => Ok(secret.read(str::to_owned)),
                Input::ForQuestion(1, Answering::Rejected(reason)) => Err(reason),
                other => panic!("{other:?}"),
            }
        };
        let most = format!("{}x", "é".repeat(secret::BYTES / 2));
        for (text, expected) in [
            ("p4ß wort", "p4ß wort"),
            // A copied line ends with a line break.
            ("p4ß\r", "p4ß"),
            ("p4ß\r\n", "p4ß"),
            // The start of the end marker is text when it does not go on.
            ("a\u{1b}[20", ""),
            (" [201~", " [201~"),
            ("", ""),
            (&most, &most),
            (&format!("{most}\r\n"), &most),
        ] {
            let result = pasted(&mut parser, text.as_bytes());
            if text.contains('\u{1b}') {
                assert!(result.unwrap_err().contains("control character"));
            } else {
                assert_eq!(result.as_deref(), Ok(expected));
            }
        }
        let too_long = format!("{most}x");
        let much_too_long = "x".repeat(100_000);
        for (text, reason) in [
            (b"one\rtwo".as_slice(), "a line break"),
            (b"tab\there", "control character"),
            (b"\xff", "UTF-8"),
            (too_long.as_bytes(), "at most 1,023 bytes"),
            (much_too_long.as_bytes(), "at most 1,023 bytes"),
        ] {
            let error = pasted(&mut parser, text).unwrap_err();
            assert!(error.starts_with("Paste rejected: "), "{error}");
            assert!(error.contains(reason), "{error}");
        }
        assert!(vault.is_wiped());

        drop(typing);
        // A paste that began while the question was open stays one, and stays one for
        // that question, whatever is open at its end. So does one that begins after it
        // has closed by itself, until the user has paused.
        for (is_left, has_next) in [(false, false), (false, true), (true, false), (true, true)] {
            let typing = vault.typing();
            let question = typing.question();
            let (before, after) = if is_left {
                (b"".as_slice(), b"\x1b[200~later\x1b[201~".as_slice())
            } else {
                (b"\x1b[200~late".as_slice(), b"r\x1b[201~".as_slice())
            };
            assert!(feed(&mut parser, before).is_empty());
            if is_left {
                typing.leave();
            } else {
                drop(typing);
            }
            let _next = has_next.then(|| vault.typing());
            let events = feed(&mut parser, after);
            assert!(
                matches!(events.as_slice(), [Input::ForQuestion(of, Answering::Paste(_))]
                    if *of == question),
                "{events:?}"
            );
            vault.pauses(PAUSE);
        }
        let events = feed(&mut parser, b"\x1b[200~plain\x1b[201~");
        assert!(matches!(
            events.as_slice(),
            [Input::PasteStarted(_), Input::PasteRejected(_)]
        ));
        assert!(vault.is_wiped());
    }

    /// What the reader had in its own memory is overwritten.
    #[test]
    fn the_buffer_of_a_paste_is_overwritten() {
        let mut paste = SecretPaste::new(1);
        for byte in b"password" {
            assert!(!paste.push(*byte));
        }
        let (start, capacity) = (paste.text.as_ptr(), paste.text.capacity());
        assert_eq!(paste.text, b"password");
        for _ in 0..2 * SecretPaste::LIMIT {
            paste.push(b'x');
        }
        assert_eq!(
            (paste.text.as_ptr(), paste.text.capacity()),
            (start, capacity)
        );
        // As on dropping it, but with the memory still there to look at.
        wipe(&mut paste.text);
        assert!(paste.text.iter().all(|byte| *byte == 0));
    }

    /// F14: a paste that would cut into the temporary-disk reserve is
    /// rejected with the reason, none of it becomes input, and the bytes
    /// after its terminator are decoded normally.
    #[test]
    fn paste_over_the_disk_reserve_is_rejected_whole() {
        let mut parser = Parser::default();
        let events = crate::spool::tests::with_available(0, || {
            feed(&mut parser, b"\x1b[200~kept out\x11\x1b[201~a")
        });
        assert!(
            matches!(
                events.as_slice(),
                [
                    Input::PasteStarted(_),
                    Input::PasteRejected(reason),
                    Input::Key(key),
                ] if reason == crate::spool::INSUFFICIENT_SPACE && key.code == KeyCode::Char('a')
            ),
            "{events:?}"
        );
        // The next paste, with room, is staged.
        let events = feed(&mut parser, b"\x1b[200~fits\x1b[201~");
        assert!(
            matches!(events.as_slice(), [Input::PasteStarted(_), Input::Paste(spool)] if spool.len == 4),
            "{events:?}"
        );
    }

    /// Completed paste files cannot fill the input queue; rejected payload controls remain data.
    #[test]
    fn one_outstanding_paste_and_reader_owned_cleanup() {
        fn paste(parser: &mut Parser, payload: &[u8]) -> Vec<Input> {
            b"\x1b[200~"
                .iter()
                .chain(payload)
                .chain(b"\x1b[201~")
                .flat_map(|byte| parser.push(*byte))
                .collect()
        }
        let mut parser = Parser::default();
        let first = paste(&mut parser, b"first");
        let [Input::PasteStarted(_), Input::Paste(spool)] = first.as_slice() else {
            panic!("first paste");
        };
        let weak = Arc::downgrade(spool);
        let rejected = paste(&mut parser, b"\x11\x13not commands");
        assert!(
            matches!(rejected.as_slice(), [Input::PasteStarted(_), Input::PasteRejected(message)] if message.contains("Busy"))
        );
        drop(first);
        assert!(
            weak.upgrade().is_some(),
            "reader retains cleanup ownership after UI drops its event"
        );
        parser.expire();
        assert!(weak.upgrade().is_none());
        let next = paste(&mut parser, b"accepted after release");
        assert!(matches!(
            next.as_slice(),
            [Input::PasteStarted(_), Input::Paste(_)]
        ));
    }
    /// Feed `bytes` and collect the inputs, with a final expiry.
    fn feed(parser: &mut Parser, bytes: &[u8]) -> Vec<Input> {
        let mut events: Vec<Input> = bytes.iter().flat_map(|byte| parser.push(*byte)).collect();
        events.extend(parser.expire());
        events
    }

    /// The decoded key of each `Input::Key`, for compact assertions.
    fn keys(events: &[Input]) -> Vec<(KeyCode, KeyModifiers)> {
        events
            .iter()
            .filter_map(|event| match event {
                Input::Key(key) => Some((key.code, key.modifiers)),
                _ => None,
            })
            .collect()
    }

    /// D3: a sequence longer than the 128-byte bound is dropped whole, up
    /// to its final byte: none of its tail is typed. The notice is kept,
    /// and the key after it decodes normally. A control key still cuts a
    /// discarded sequence short, so Ctrl+Q always quits.
    #[test]
    fn overlong_csi_is_dropped_without_typing() {
        let mut parser = Parser::default();
        let mut bytes = b"\x1b[".to_vec();
        bytes.extend(std::iter::repeat_n(b'1', 200));
        bytes.extend(b"~a");
        let events = feed(&mut parser, &bytes);
        assert!(
            matches!(events.first(), Some(Input::Notice(text)) if text == "Unsupported terminal sequence"),
            "{events:?}"
        );
        assert_eq!(
            keys(&events),
            vec![(KeyCode::Char('a'), KeyModifiers::NONE)],
            "{events:?}"
        );
        // Parameters and intermediates of any length are all skipped.
        let mut bytes = b"\x1b[".to_vec();
        bytes.extend(std::iter::repeat_n(b';', 300));
        bytes.extend(b" $m");
        bytes.extend(b"\x1b[A");
        let events = feed(&mut parser, &bytes);
        assert_eq!(
            keys(&events),
            vec![(KeyCode::Up, KeyModifiers::NONE)],
            "{events:?}"
        );
        // A control key ends the discard and is decoded.
        let mut bytes = b"\x1b[".to_vec();
        bytes.extend(std::iter::repeat_n(b'2', 150));
        bytes.push(0x11);
        let events = feed(&mut parser, &bytes);
        assert_eq!(
            keys(&events),
            vec![(KeyCode::Char('q'), KeyModifiers::CONTROL)],
            "{events:?}"
        );
        // A sequence of exactly the bound still decodes.
        let mut bytes = b"\x1b[".to_vec();
        bytes.extend(std::iter::repeat_n(b'0', 124));
        bytes.extend(b"1A");
        let events = feed(&mut parser, &bytes);
        assert_eq!(bytes.len(), 128);
        assert_eq!(
            keys(&events),
            vec![(KeyCode::Up, KeyModifiers::NONE)],
            "{events:?}"
        );
    }

    /// D3: a discard ends at the first byte that cannot continue a CSI
    /// sequence. DEL and UTF-8 text decode as typed, both right after the
    /// bound and later in the discard.
    #[test]
    fn overlong_csi_discard_ends_on_del_and_text() {
        let overlong = |tail: &[u8]| {
            let mut bytes = b"\x1b[".to_vec();
            bytes.extend(std::iter::repeat_n(b'1', 200));
            bytes.extend(tail);
            bytes
        };
        let backspace = (KeyCode::Backspace, KeyModifiers::NONE);
        let accent = (KeyCode::Char('é'), KeyModifiers::NONE);
        for (tail, expected) in [
            (&b"\x7f"[..], vec![backspace]),
            ("é".as_bytes(), vec![accent]),
            (
                "é1".as_bytes(),
                vec![accent, (KeyCode::Char('1'), KeyModifiers::NONE)],
            ),
        ] {
            let mut parser = Parser::default();
            let events = feed(&mut parser, &overlong(tail));
            assert_eq!(keys(&events), expected, "{tail:?}: {events:?}");
        }
        // The byte that crosses the bound is itself DEL or text.
        for (tail, expected) in [(&b"\x7f"[..], backspace), ("é".as_bytes(), accent)] {
            let mut parser = Parser::default();
            let mut bytes = b"\x1b[".to_vec();
            bytes.extend(std::iter::repeat_n(b'1', 126));
            bytes.extend(tail);
            let events = feed(&mut parser, &bytes);
            assert!(
                matches!(events.first(), Some(Input::Notice(text)) if text == "Unsupported terminal sequence"),
                "{tail:?}: {events:?}"
            );
            assert_eq!(keys(&events), vec![expected], "{tail:?}: {events:?}");
        }
    }

    /// D3: when input goes quiet in the middle of a discard, the sequence
    /// is over. Digits, spaces and punctuation typed next are text.
    #[test]
    fn quiet_input_ends_an_unterminated_discard() {
        let mut parser = Parser::default();
        let mut bytes = b"\x1b[".to_vec();
        bytes.extend(std::iter::repeat_n(b'1', 200));
        let events = feed(&mut parser, &bytes);
        assert!(keys(&events).is_empty(), "{events:?}");
        let events = feed(&mut parser, b"2 ;");
        assert_eq!(
            keys(&events),
            vec![
                (KeyCode::Char('2'), KeyModifiers::NONE),
                (KeyCode::Char(' '), KeyModifiers::NONE),
                (KeyCode::Char(';'), KeyModifiers::NONE),
            ],
            "{events:?}"
        );
    }

    /// F9: Ctrl+Q after a half-sent CSI or SS3 sequence still quits.
    #[test]
    fn control_key_interrupts_incomplete_csi() {
        for prefix in [&b"\x1b[1"[..], b"\x1b[1;", b"\x1bO", b"\x1b[", b"\x1b[<0;1"] {
            let mut parser = Parser::default();
            let mut bytes = prefix.to_vec();
            bytes.push(0x11);
            let events = feed(&mut parser, &bytes);
            assert_eq!(
                keys(&events),
                vec![(KeyCode::Char('q'), KeyModifiers::CONTROL)],
                "{prefix:?}: {events:?}"
            );
        }
    }

    /// F9: legacy `~` keys, kitty keypad and functional codes, key
    /// repeats and focus reports decode to the expected keys.
    #[test]
    fn decode_tilde_u_and_focus_sequences() {
        let cases: &[(&[u8], KeyCode, KeyModifiers)] = &[
            (b"\x1b[5~", KeyCode::PageUp, KeyModifiers::NONE),
            (b"\x1b[6~", KeyCode::PageDown, KeyModifiers::NONE),
            (b"\x1b[1~", KeyCode::Home, KeyModifiers::NONE),
            (b"\x1b[7~", KeyCode::Home, KeyModifiers::NONE),
            (b"\x1b[4~", KeyCode::End, KeyModifiers::NONE),
            (b"\x1b[8~", KeyCode::End, KeyModifiers::NONE),
            (b"\x1b[3~", KeyCode::Delete, KeyModifiers::NONE),
            (b"\x1b[5;5~", KeyCode::PageUp, KeyModifiers::CONTROL),
            (b"\x1b[6;2~", KeyCode::PageDown, KeyModifiers::SHIFT),
            (b"\x1b[11~", KeyCode::F(1), KeyModifiers::NONE),
            (b"\x1b[15~", KeyCode::F(5), KeyModifiers::NONE),
            (b"\x1b[17~", KeyCode::F(6), KeyModifiers::NONE),
            (b"\x1b[21~", KeyCode::F(10), KeyModifiers::NONE),
            (b"\x1b[23~", KeyCode::F(11), KeyModifiers::NONE),
            (b"\x1b[24~", KeyCode::F(12), KeyModifiers::NONE),
            // Shift+F5 to Shift+F12 as Terminal.app sends them, then as others.
            (b"\x1b[25~", KeyCode::F(5), KeyModifiers::SHIFT),
            (b"\x1b[26~", KeyCode::F(6), KeyModifiers::SHIFT),
            (b"\x1b[28~", KeyCode::F(7), KeyModifiers::SHIFT),
            (b"\x1b[29~", KeyCode::F(8), KeyModifiers::SHIFT),
            (b"\x1b[31~", KeyCode::F(9), KeyModifiers::SHIFT),
            (b"\x1b[32~", KeyCode::F(10), KeyModifiers::SHIFT),
            (b"\x1b[33~", KeyCode::F(11), KeyModifiers::SHIFT),
            (b"\x1b[34~", KeyCode::F(12), KeyModifiers::SHIFT),
            (b"\x1b[21;2~", KeyCode::F(10), KeyModifiers::SHIFT),
            (
                b"\x1b[32;5~",
                KeyCode::F(10),
                KeyModifiers::SHIFT.union(KeyModifiers::CONTROL),
            ),
            // Kitty keypad and functional codes.
            (b"\x1b[57345u", KeyCode::Enter, KeyModifiers::NONE),
            (b"\x1b[57350u", KeyCode::Left, KeyModifiers::NONE),
            (b"\x1b[57353;5u", KeyCode::Down, KeyModifiers::CONTROL),
            (b"\x1b[57354u", KeyCode::PageUp, KeyModifiers::NONE),
            (b"\x1b[57357u", KeyCode::End, KeyModifiers::NONE),
            (b"\x1b[57364u", KeyCode::F(1), KeyModifiers::NONE),
            (b"\x1b[57398u", KeyCode::F(35), KeyModifiers::NONE),
        ];
        for (bytes, code, modifiers) in cases {
            let mut parser = Parser::default();
            let events = feed(&mut parser, bytes);
            assert_eq!(
                keys(&events),
                vec![(*code, *modifiers)],
                "{bytes:?}: {events:?}"
            );
        }
        // Unsupported `~` keys (Insert) and functional keys are ignored.
        for bytes in [&b"\x1b[2~"[..], b"\x1b[99~", b"\x1b[57399u"] {
            let mut parser = Parser::default();
            assert!(feed(&mut parser, bytes).is_empty(), "{bytes:?}");
        }
        // A kitty repeat is a Repeat; a release is a Release.
        let mut parser = Parser::default();
        let events = feed(&mut parser, b"\x1b[97;1:2u\x1b[97;1:3u");
        let kinds: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                Input::Key(key) => Some((key.code, key.kind)),
                _ => None,
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                (KeyCode::Char('a'), KeyEventKind::Repeat),
                (KeyCode::Char('a'), KeyEventKind::Release)
            ]
        );
        // Focus reports.
        let mut parser = Parser::default();
        let events = feed(&mut parser, b"\x1b[I\x1b[O");
        assert!(
            matches!(events.as_slice(), [Input::FocusGained, Input::FocusLost]),
            "{events:?}"
        );
    }
    /// Control/functional keys cannot insert spaces or private-use characters; repeated Escape cancels.
    #[test]
    fn non_text_keys_and_repeated_escape() {
        let mut parser = Parser::default();
        let events: Vec<_> =
            b"\0\x1b[57348u\x1b[57358u\x1b[57441u\x1b[63743u\x1b[<128;1;1M\x1b\x1b"
                .iter()
                .flat_map(|byte| parser.push(*byte))
                .collect();
        assert!(matches!(
            events.as_slice(),
            [
                Input::Key(KeyEvent {
                    code: KeyCode::Char(' '),
                    modifiers: KeyModifiers::CONTROL,
                    ..
                }),
                Input::Key(KeyEvent {
                    code: KeyCode::Esc,
                    ..
                })
            ]
        ));
        assert!(matches!(
            parser.expire().as_slice(),
            [Input::Key(KeyEvent {
                code: KeyCode::Esc,
                ..
            })]
        ));
        assert!(matches!(
            parser.push(b'x').as_slice(),
            [Input::Key(KeyEvent {
                code: KeyCode::Char('x'),
                ..
            })]
        ));
        assert!(parser.push(0xe7).is_empty());
        assert!(matches!(
            parser.push(0x11).as_slice(),
            [Input::Key(KeyEvent {
                code: KeyCode::Char('q'),
                modifiers: KeyModifiers::CONTROL,
                ..
            })]
        ));
        assert!(parser.push(0xf0).is_empty());
        assert!(matches!(
            parser.push(b'z').as_slice(),
            [Input::Key(KeyEvent {
                code: KeyCode::Char('z'),
                ..
            })]
        ));
    }
    /// O01: terminal string replies (OSC colour reports ended by BEL or ST,
    /// DCS, APC) are consumed whole: their text is not typed and a BEL
    /// terminator is not Ctrl+G. A lone `ESC ]` that nothing follows is
    /// still Alt+], and a control key interrupts an unterminated reply.
    /// An overlong, unterminated string being skipped ends at an Escape
    /// that does not start ST: a paste right behind it still arrives.
    #[test]
    fn a_skipped_overlong_string_does_not_swallow_a_paste() {
        let mut parser = Parser::default();
        let mut bytes = b"\x1b]52;c;".to_vec();
        bytes.extend(std::iter::repeat_n(b'a', 2 * STRING_LIMIT));
        bytes.extend(b"\x1b[200~hello\x1b[201~");
        let events: Vec<Input> = bytes.iter().flat_map(|byte| parser.push(*byte)).collect();
        assert!(
            matches!(events.as_slice(), [Input::PasteStarted(_), Input::Paste(_)]),
            "{events:?}"
        );
    }

    #[test]
    fn terminal_string_replies_are_not_typed() {
        let mut parser = Parser::default();
        let typed = |parser: &mut Parser, bytes: &[u8]| -> Vec<Input> {
            bytes.iter().flat_map(|byte| parser.push(*byte)).collect()
        };
        for reply in [
            &b"\x1b]10;rgb:d2d2/d2d2/d2d2\x07"[..],
            b"\x1b]11;rgb:0000/0000/0000\x1b\\",
            b"\x1bP>|xterm(390)\x1b\\",
            b"\x1b_Gi=1;OK\x1b\\",
        ] {
            let events = typed(&mut parser, reply);
            assert!(events.is_empty(), "{reply:?}: {events:?}");
            assert!(parser.expire().is_empty());
        }
        // Typing continues normally afterwards.
        assert!(matches!(
            typed(&mut parser, b"x").as_slice(),
            [Input::Key(KeyEvent {
                code: KeyCode::Char('x'),
                ..
            })]
        ));
        // Alt+] on its own.
        assert!(typed(&mut parser, b"\x1b]").is_empty());
        assert!(matches!(
            parser.expire().as_slice(),
            [Input::Key(KeyEvent {
                code: KeyCode::Char(']'),
                modifiers: KeyModifiers::ALT,
                ..
            })]
        ));
        // Alt+] typed with text right behind it: once input goes quiet the
        // unfinished "reply" is replayed as the keys it was.
        assert!(typed(&mut parser, b"\x1b]ab").is_empty());
        assert!(matches!(
            parser.expire().as_slice(),
            [
                Input::Key(KeyEvent {
                    code: KeyCode::Char(']'),
                    modifiers: KeyModifiers::ALT,
                    ..
                }),
                Input::Key(KeyEvent {
                    code: KeyCode::Char('a'),
                    ..
                }),
                Input::Key(KeyEvent {
                    code: KeyCode::Char('b'),
                    ..
                }),
            ]
        ));
        // A control key cuts an unfinished string short: it was typed, so
        // its keys are replayed before the control key (Escape, then
        // "Please" and Enter arriving in one read keep every key).
        let keys = |events: &[Input]| -> Vec<(KeyCode, KeyModifiers)> {
            events
                .iter()
                .map(|event| match event {
                    Input::Key(key) => (key.code, key.modifiers),
                    other => panic!("{other:?}"),
                })
                .collect()
        };
        let none = KeyModifiers::NONE;
        assert_eq!(
            keys(&typed(&mut parser, b"\x1bPlease\r")),
            [
                (KeyCode::Char('P'), KeyModifiers::ALT),
                (KeyCode::Char('l'), none),
                (KeyCode::Char('e'), none),
                (KeyCode::Char('a'), none),
                (KeyCode::Char('s'), none),
                (KeyCode::Char('e'), none),
                (KeyCode::Enter, none),
            ]
        );
        assert_eq!(
            keys(&typed(&mut parser, b"\x1b]x\x11")),
            [
                (KeyCode::Char(']'), KeyModifiers::ALT),
                (KeyCode::Char('x'), none),
                (KeyCode::Char('q'), KeyModifiers::CONTROL),
            ]
        );
        // Alt+] straight after Alt+] or before Alt+f keeps both keys.
        assert_eq!(
            keys(&typed(&mut parser, b"\x1b]\x1bf")),
            [
                (KeyCode::Char(']'), KeyModifiers::ALT),
                (KeyCode::Char('f'), KeyModifiers::ALT),
            ]
        );
        assert_eq!(
            keys(&typed(&mut parser, b"\x1b]a\x1b]")),
            [
                (KeyCode::Char(']'), KeyModifiers::ALT),
                (KeyCode::Char('a'), none),
            ]
        );
        assert_eq!(
            keys(&parser.expire()),
            [(KeyCode::Char(']'), KeyModifiers::ALT)]
        );
        assert_eq!(
            keys(&typed(&mut parser, b"y")),
            [(KeyCode::Char('y'), none)]
        );
        // An overlong reply is skipped whole.
        let mut long = b"\x1b]52;c;".to_vec();
        long.extend(std::iter::repeat_n(b'A', 3 * STRING_LIMIT));
        long.extend_from_slice(b"\x1b\\z");
        assert!(matches!(
            typed(&mut parser, &long).as_slice(),
            [Input::Key(KeyEvent {
                code: KeyCode::Char('z'),
                ..
            })]
        ));
        // Skipping an overlong string stops once input goes quiet.
        let mut unfinished = b"\x1b]52;c;".to_vec();
        unfinished.extend(std::iter::repeat_n(b'A', 2 * STRING_LIMIT));
        assert!(typed(&mut parser, &unfinished).is_empty());
        parser.expire();
        assert_eq!(
            keys(&typed(&mut parser, b"w")),
            [(KeyCode::Char('w'), none)]
        );
        // Other Alt keys are unchanged.
        assert!(matches!(
            typed(&mut parser, b"\x1bf").as_slice(),
            [Input::Key(KeyEvent {
                code: KeyCode::Char('f'),
                modifiers: KeyModifiers::ALT,
                ..
            })]
        ));
    }

    /// A multi-megabyte paste never builds a payload-sized buffer and preserves embedded controls.
    #[test]
    fn streaming_paste_arbitrary_splits_and_controls() {
        let mut parser = Parser::default();
        let mut events = Vec::new();
        for byte in b"\x1b[200~" {
            events.extend(parser.push(*byte));
        }
        assert!(matches!(events.as_slice(), [Input::PasteStarted(_)]));
        events.clear();
        let block = "界\r\n\x11\x13\x1b[20x".as_bytes();
        for _ in 0..100_000 {
            for byte in block {
                assert!(parser.push(*byte).is_empty());
            }
            let paste = parser.paste.as_ref().unwrap();
            assert!(paste.buffer.len() <= 64 << 10);
            assert!(paste.prefix.len() <= 6);
        }
        for byte in b"\x1b[201~" {
            events.extend(parser.push(*byte));
        }
        let [Input::Paste(spool)] = events.as_slice() else {
            panic!("missing completed paste")
        };
        assert_eq!(spool.len, block.len() as u64 * 100_000);
        let mut reader = spool.reader();
        let mut bytes = vec![0; block.len()];
        for _ in 0..100_000 {
            reader.read_exact(&mut bytes).unwrap();
            assert_eq!(bytes, block);
        }
    }
    /// CSI-u modifiers/releases, legacy navigation/mouse and capability replies share one reader.
    #[test]
    fn keyboard_mouse_and_capability_normalization() {
        for (sequence, code, modifiers) in [
            ("\x1b[115;9u", KeyCode::Char('s'), KeyModifiers::SUPER),
            (
                "\x1b[115;10u",
                KeyCode::Char('s'),
                KeyModifiers::SUPER | KeyModifiers::SHIFT,
            ),
            (
                "\x1b[122;10u",
                KeyCode::Char('z'),
                KeyModifiers::SUPER | KeyModifiers::SHIFT,
            ),
            ("\x13", KeyCode::Char('s'), KeyModifiers::CONTROL),
        ] {
            let mut parser = Parser::default();
            let events: Vec<_> = sequence.bytes().flat_map(|b| parser.push(b)).collect();
            assert!(
                matches!(events.as_slice(), [Input::Key(found)] if *found == KeyEvent::new(code, modifiers))
            );
        }
        let mut parser = Parser::default();
        let events: Vec<_> = b"\x1b[?1u\x1b[113;9:3u\x1b[<0;2;3M"
            .iter()
            .flat_map(|b| parser.push(*b))
            .collect();
        assert!(matches!(
            events.as_slice(),
            [
                Input::KeyboardSupported,
                Input::Key(KeyEvent {
                    kind: KeyEventKind::Release,
                    ..
                }),
                Input::Pointer(MouseEvent {
                    column: 1,
                    row: 2,
                    ..
                })
            ]
        ));
    }
    /// Ptyxis leaves out the press of every quick click after the third. Each
    /// still arrives as a whole click, and so does a drag that begins with one.
    #[test]
    fn a_quick_click_without_its_press_is_completed() {
        let mut parser = Parser::default();
        let mut reports = |bytes: &[u8]| -> Vec<_> {
            let events = feed(&mut parser, bytes).into_iter();
            let report = |event| match event {
                Input::Pointer(mouse) => (false, mouse.kind, mouse.column, mouse.row),
                Input::MissedPress(mouse, _) => (true, mouse.kind, mouse.column, mouse.row),
                _ => panic!("not a mouse report"),
            };
            events.map(report).collect()
        };
        let down = MouseEventKind::Down(MouseButton::Left);
        let up = MouseEventKind::Up(MouseButton::Left);
        let drag = MouseEventKind::Drag(MouseButton::Left);
        for _ in 0..3 {
            assert_eq!(
                reports(b"\x1b[<0;2;1M\x1b[<0;2;1m"),
                [(false, down, 1, 0), (false, up, 1, 0)]
            );
        }
        for _ in 0..3 {
            assert_eq!(
                reports(b"\x1b[<35;2;1M\x1b[<0;2;1m"),
                [
                    (false, MouseEventKind::Moved, 1, 0),
                    (true, down, 1, 0),
                    (false, up, 1, 0)
                ]
            );
        }
        // The press was where the pointer was last seen without the button.
        assert_eq!(
            reports(b"\x1b[<35;3;1M\x1b[<32;2;1M\x1b[<32;6;1M\x1b[<0;6;1m"),
            [
                (false, MouseEventKind::Moved, 2, 0),
                (true, down, 2, 0),
                (false, drag, 1, 0),
                (false, drag, 5, 0),
                (false, up, 5, 0)
            ]
        );
    }

    /// Which releases are taken for a click whose press was left out: those
    /// that follow three quick clicks of the same button in the same place.
    #[test]
    fn a_release_alone_is_a_click_only_after_three_quick_ones() {
        let (left, right) = (MouseButton::Left, MouseButton::Right);
        let report = |kind, (column, row), modifiers| MouseEvent {
            kind,
            column,
            row,
            modifiers,
        };
        let here = (5, 5);
        // The button, the cell and the wait before each click, and those of the
        // releases that follow without a press.
        type Click = (MouseButton, (u16, u16), u64);
        let quick = |cell| (left, cell, 400);
        let cases: [(&str, Vec<Click>, Vec<Click>, bool); 16] = [
            ("three", vec![quick(here); 3], vec![quick(here)], true),
            (
                "a pause before them",
                vec![(left, here, 9000), quick(here), quick(here)],
                vec![quick(here)],
                true,
            ),
            (
                "many, longer than one may take",
                vec![quick(here); 3],
                vec![quick(here); 9],
                true,
            ),
            (
                "slow double-clicks allowed",
                vec![(left, here, 1000); 3],
                vec![(left, here, 1300)],
                true,
            ),
            ("two", vec![quick(here); 2], vec![quick(here)], false),
            (
                "a pause between them",
                vec![quick(here), quick(here), (left, here, 2000)],
                vec![quick(here)],
                false,
            ),
            (
                "a pause after them",
                vec![quick(here); 3],
                vec![(left, here, 2000)],
                false,
            ),
            // A few pixels can be another cell.
            (
                "around a corner of four cells",
                vec![quick(here), quick((6, 5)), quick((5, 4))],
                vec![quick((6, 4)), quick((4, 5)), quick(here)],
                true,
            ),
            (
                "on both sides of the first",
                vec![quick(here), quick(here), quick((4, 5))],
                vec![quick((6, 5)), quick((5, 6))],
                true,
            ),
            (
                "from another place on",
                vec![quick((3, 5)), quick(here), quick((6, 5)), quick((6, 5))],
                vec![quick((6, 5))],
                true,
            ),
            (
                "one elsewhere",
                vec![quick(here), quick((5, 7)), quick(here)],
                vec![quick(here)],
                false,
            ),
            (
                "the release elsewhere",
                vec![quick(here); 3],
                vec![quick((7, 5))],
                false,
            ),
            (
                "of the right button",
                vec![(right, here, 400); 3],
                vec![(right, here, 400)],
                true,
            ),
            (
                "of another button",
                vec![quick(here); 3],
                vec![(right, here, 400)],
                false,
            ),
            (
                "another button between them",
                vec![quick(here), (right, here, 400), quick(here)],
                vec![quick(here)],
                false,
            ),
            (
                "of two buttons",
                vec![quick(here), quick(here), (right, here, 400)],
                vec![(right, here, 400)],
                false,
            ),
        ];
        for (name, clicks, releases, completed) in cases {
            let mut state = Clicks::default();
            let mut now = Instant::now();
            for (button, cell, wait) in clicks {
                now += Duration::from_millis(wait);
                for kind in [MouseEventKind::Down(button), MouseEventKind::Up(button)] {
                    let report = report(kind, cell, KeyModifiers::NONE);
                    assert_eq!(state.missing_press(&report, now), None, "{name}");
                }
            }
            for (button, cell, wait) in releases {
                now += Duration::from_millis(wait);
                let modifiers = KeyModifiers::ALT;
                let up = report(MouseEventKind::Up(button), cell, modifiers);
                let down = report(MouseEventKind::Down(button), cell, modifiers);
                assert_eq!(
                    state.missing_press(&up, now),
                    completed.then_some((down, now)),
                    "{name}: {cell:?}"
                );
            }
        }
    }

    /// A press that was left out is dated by the three clicks before it: as long
    /// before its release as the longest of them held the button.
    #[test]
    fn a_missed_press_is_dated_by_the_clicks_before() {
        let left = MouseButton::Left;
        let (down, up) = (MouseEventKind::Down(left), MouseEventKind::Up(left));
        let mut clicks = Clicks::default();
        let mut now = Instant::now();
        // The time in milliseconds from the press that was left out until the
        // report, which comes `wait` after the one before it.
        let mut report = |wait, kind, column| {
            now += Duration::from_millis(wait);
            let mouse = MouseEvent {
                kind,
                column,
                row: 0,
                modifiers: KeyModifiers::NONE,
            };
            let press = clicks.missing_press(&mouse, now);
            press.map(|(_, at)| (now - at).as_millis())
        };
        for hold in [300, 70, 90, 60] {
            assert_eq!(report(50, down, 5), None);
            assert_eq!(report(hold, up, 5), None);
        }
        assert_eq!(report(120, up, 5), Some(90));
        // A move out of the cell shows a press too. How long that one holds the
        // button is not a click's time.
        assert_eq!(report(120, MouseEventKind::Drag(left), 6), Some(90));
        assert_eq!(report(500, up, 6), None);
        assert_eq!(report(120, up, 5), Some(90));
        for hold in [40, 50, 30] {
            assert_eq!(report(50, down, 5), None);
            assert_eq!(report(hold, up, 5), None);
        }
        assert_eq!(report(120, up, 5), Some(50));
        // The button of a click that moves is held until its release, too.
        assert_eq!(report(500, down, 5), None);
        assert_eq!(report(20, MouseEventKind::Drag(left), 6), None);
        assert_eq!(report(50, up, 6), None);
        for hold in [40, 30] {
            assert_eq!(report(50, down, 5), None);
            assert_eq!(report(hold, up, 5), None);
        }
        assert_eq!(report(120, up, 5), Some(70));
    }

    /// Legacy mouse release, shifted Unicode keys, and slow split UTF-8 cannot become stray text.
    #[test]
    fn legacy_mouse_and_fragmented_utf8() {
        let mut parser = Parser::default();
        let events: Vec<_> = b"\x1b[M#!!\x1b[35;1;1M\x1b[97:65;2u"
            .iter()
            .flat_map(|byte| parser.push(*byte))
            .collect();
        assert!(matches!(
            events.as_slice(),
            [
                Input::Pointer(MouseEvent {
                    kind: MouseEventKind::Up(MouseButton::Left),
                    ..
                }),
                Input::Pointer(MouseEvent {
                    kind: MouseEventKind::Up(MouseButton::Left),
                    ..
                }),
                Input::Key(KeyEvent {
                    code: KeyCode::Char('A'),
                    ..
                })
            ]
        ));
        let mut reply = Parser::default();
        for byte in b"\x1b[?1" {
            assert!(reply.push(*byte).is_empty());
        }
        assert!(reply.expire().is_empty());
        assert!(matches!(
            reply.push(b'u').as_slice(),
            [Input::KeyboardSupported]
        ));
        let mut parser = Parser::default();
        assert!(parser.push(0xe7).is_empty());
        assert!(parser.expire().is_empty());
        assert!(parser.push(0x95).is_empty());
        assert!(matches!(
            parser.push(0x8c).as_slice(),
            [Input::Key(KeyEvent {
                code: KeyCode::Char('界'),
                ..
            })]
        ));
    }

    /// Cancelled and invalid/unterminated pastes cannot become ordinary shortcut events.
    #[test]
    fn cancellation_drains_paste_without_emitting_text() {
        let mut parser = Parser::default();
        let events: Vec<_> = b"\x1b[200~".iter().flat_map(|b| parser.push(*b)).collect();
        let [Input::PasteStarted(cancel)] = events.as_slice() else {
            panic!()
        };
        cancel.cancel();
        let events: Vec<_> = b"abc\x11\x1b[201~"
            .iter()
            .flat_map(|b| parser.push(*b))
            .collect();
        assert!(matches!(events.as_slice(), [Input::Notice(_)]));
        assert!(parser.pending.is_empty());
        assert!(parser.paste.is_none());
    }
}
