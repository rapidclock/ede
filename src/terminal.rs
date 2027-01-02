//! Sole owner of terminal modes and Unix signal subscriptions.

use std::{
    cell::Cell,
    env,
    fs::File,
    io::{self, IsTerminal, Write},
    os::fd::{AsFd, AsRawFd},
    os::unix::fs::OpenOptionsExt,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use crossterm::{cursor, event, execute, terminal};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::termios::{self, SetArg, Termios};
use nix::unistd::{getpgid, getpgrp, getpid, getppid, getsid, tcgetpgrp};
use signal_hook::{SigId, consts::signal::*, flag, low_level};

mod tmux;

/// One acquired terminal resource, restored in reverse acquisition order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Mode {
    Raw,
    AlternateScreen,
    HiddenCursor,
    Mouse,
    Paste,
    Focus,
    Keyboard,
}

/// Ordered acquisition; each operation has a corresponding independent restoration attempt.
const MODES: [Mode; 6] = [
    Mode::Raw,
    Mode::AlternateScreen,
    Mode::HiddenCursor,
    Mode::Mouse,
    Mode::Paste,
    Mode::Focus,
];

/// Small failure-injection seam around actual terminal side effects.
pub(crate) trait TerminalDriver {
    /// Enable or disable a single resource; disabling must be idempotent.
    fn set(&mut self, mode: Mode, enabled: bool) -> io::Result<()>;
    /// Ask for keyboard enhancement support without waiting for a reply.
    fn query_keyboard(&mut self) -> io::Result<()> {
        Ok(())
    }
    /// Check foreground ownership against the terminal used for input.
    fn foreground(&self) -> bool {
        false
    }
}

/// The controlling tty is explicit when fd 0 was supplied by a producer.
#[derive(Default)]
pub(crate) struct UnixTerminal {
    tty: Option<File>,
    raw: Option<Termios>,
    output_lost: Rc<Cell<bool>>,
}

/// The clipboard request was handed off, skipped, or left a partial frame on the tty.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ClipboardWrite {
    Sent,
    Unavailable,
    TmuxFailed(TmuxClipboardFailure),
    TmuxPartial {
        sent: usize,
        total: usize,
        failure: TmuxClipboardFailure,
    },
    /// The terminal stalled, or took too long, part way through the frame;
    /// it was ended without applying it, and output can continue.
    Cancelled,
    /// A partial frame could not be ended: the terminal may still be reading
    /// the control string, so no more output can be sent.
    Lost,
}

/// Why a targeted tmux handoff could not be completed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TmuxClipboardFailure {
    Multiple(usize),
    NoClient,
    Disabled,
    Timeout,
    Rejected,
    Command,
    Interrupted,
}

impl TmuxClipboardFailure {
    pub(crate) fn message(self) -> String {
        match self {
            Self::Multiple(count) => format!(
                "{count} tmux clients | Detach {} or enable sharing in Clipboard Settings",
                if count == 2 { "one" } else { "all but one" }
            ),
            Self::NoClient => "No writable tmux client | Focus this pane".into(),
            Self::Disabled => "tmux clipboard is off | Check set-clipboard".into(),
            Self::Timeout => "tmux timed out | Check clipboard before retrying".into(),
            Self::Rejected => "tmux clipboard target changed | Check clients and settings".into(),
            Self::Command => "tmux clipboard command failed".into(),
            Self::Interrupted => "tmux clipboard request interrupted".into(),
        }
    }
}

impl UnixTerminal {
    /// Validate the controlling terminal before touching the inherited data descriptor.
    pub(crate) fn controlling() -> io::Result<Self> {
        let tty = File::options().read(true).write(true).open("/dev/tty")?;
        if tcgetpgrp(&tty)? != getpgrp() {
            return Err(io::Error::other(
                "controlling terminal is not in the foreground",
            ));
        }
        termios::tcgetattr(&tty)?;
        size_of(&tty)?;
        Ok(Self {
            tty: Some(tty),
            raw: None,
            output_lost: Rc::default(),
        })
    }

    /// Independent CLOEXEC handle for the single terminal input decoder.
    pub(crate) fn input(&self) -> io::Result<Option<File>> {
        self.tty
            .as_ref()
            .map(|_| {
                File::options()
                    .read(true)
                    .custom_flags(nix::libc::O_NONBLOCK)
                    .open("/dev/tty")
            })
            .transpose()
    }

    /// Keep the normal stdout path and use the controlling tty in stream mode.
    pub(crate) fn output(&self) -> io::Result<TerminalOutput> {
        Ok(TerminalOutput {
            tty: self.tty.as_ref().map(File::try_clone).transpose()?,
            lost: self.output_lost.clone(),
        })
    }

    /// Obtain geometry from the same endpoint used for display and input.
    pub(crate) fn size(&self) -> io::Result<(u16, u16)> {
        self.tty.as_ref().map_or_else(terminal::size, size_of)
    }

    /// Reopen the renderer's tty without changing flags on its existing descriptor.
    fn clipboard_output(&self) -> io::Result<File> {
        let path = if self.tty.is_some() {
            std::path::PathBuf::from("/dev/tty")
        } else {
            nix::unistd::ttyname(io::stdout())?
        };
        let tty = File::options()
            .write(true)
            .custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOCTTY)
            .open(path)?;
        if tcgetpgrp(&tty)? != getpgrp() {
            return Err(io::Error::other("clipboard tty is not in the foreground"));
        }
        Ok(tty)
    }
}

/// Keep the complete frame under one output owner, including short writes.
///
/// A frame that fails after its first byte leaves the terminal inside an
/// unfinished control string. `cancel` then ends that string; only if it
/// cannot is the output lost.
fn clipboard_frame(
    send: impl FnOnce(&mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()>,
    mut write: impl FnMut(&[u8]) -> io::Result<usize>,
    cancel: impl FnOnce() -> io::Result<()>,
) -> ClipboardWrite {
    let mut started = false;
    let sent = send(&mut |mut bytes| {
        while !bytes.is_empty() {
            let count = write(bytes)?;
            if count == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            started = true;
            bytes = &bytes[count..];
        }
        Ok(())
    });
    match sent {
        Ok(()) => ClipboardWrite::Sent,
        Err(_) if started => match cancel() {
            Ok(()) => ClipboardWrite::Cancelled,
            Err(_) => ClipboardWrite::Lost,
        },
        Err(_) => ClipboardWrite::Unavailable,
    }
}

/// Time limits for writing one OSC 52 frame to the tty.
#[derive(Clone, Copy, Debug)]
struct FrameLimits {
    /// How long a busy tty may delay the first byte; the frame is then skipped.
    admission: Duration,
    /// How long a started frame may go without the tty accepting a byte.
    stall: Duration,
    /// The longest a started frame may take in all.
    total: Duration,
}

/// The limits for real terminals.
const FRAME_LIMITS: FrameLimits = FrameLimits {
    admission: Duration::from_millis(25),
    stall: Duration::from_secs(1),
    total: Duration::from_secs(10),
};

/// Bytes that end an unfinished OSC string without applying it: CAN aborts a
/// control string in VT-compatible parsers, and ST ends one in a terminal that
/// ignores CAN there.
const CANCEL_FRAME: &[u8] = b"\x18\x1b\\";

/// How often a write waiting for a full tty checks for a termination signal.
const SIGNAL_CHECK: Duration = Duration::from_millis(50);

/// A tty write to run under the copy's authority, and how it is run.
type Admit<'a> = dyn FnMut(&mut dyn FnMut() -> io::Result<usize>) -> io::Result<usize> + 'a;

/// Writes one clipboard frame to a nonblocking tty within [`FrameLimits`],
/// and cancels a frame that cannot finish.
struct FrameWriter<'a> {
    tty: &'a File,
    limits: FrameLimits,
    /// When the current wait gives up.
    deadline: Option<Instant>,
    /// When the whole started frame gives up.
    finish_by: Option<Instant>,
    /// Whether any byte of the frame reached the tty.
    started: bool,
    /// Waits for the tty to accept output; [`wait_writable`] outside tests.
    wait: WaitWritable,
    /// The last wait reported readiness, yet the write after it was refused.
    false_ready: bool,
}

/// Wait up to an interval for a tty to accept output, saying whether it
/// reported readiness.
type WaitWritable = fn(&File, Duration) -> io::Result<bool>;

impl<'a> FrameWriter<'a> {
    fn new(tty: &'a File, limits: FrameLimits) -> Self {
        Self {
            tty,
            limits,
            deadline: None,
            finish_by: None,
            started: false,
            wait: wait_writable,
            false_ready: false,
        }
    }

    /// Wait before retrying a write the tty refused with `WouldBlock`.
    ///
    /// A tty that reports readiness the next write still refuses would make
    /// `poll` return at once on every attempt; after such a report the
    /// interval is slept instead, so attempts stay bounded.
    fn pause(&mut self, interval: Duration) -> io::Result<()> {
        if std::mem::take(&mut self.false_ready) {
            std::thread::sleep(interval);
            return Ok(());
        }
        self.false_ready = (self.wait)(self.tty, interval)?;
        Ok(())
    }

    /// Write some of `remaining`, returning how much the tty took.
    ///
    /// Before the first byte, a job-control or termination signal, a tty no
    /// longer in the `foreground`, or a tty busy past the admission limit
    /// skips the frame (`Interrupted` or `TimedOut`); `admit` runs the first
    /// write under the copy's authority. Once started, only termination
    /// interrupts, and the stall and total limits apply.
    fn write(
        &mut self,
        remaining: &[u8],
        admit: &mut Admit<'_>,
        foreground: &dyn Fn() -> bool,
        interrupted: &dyn Fn() -> bool,
        terminating: &dyn Fn() -> bool,
    ) -> io::Result<usize> {
        let mut tty = self.tty;
        loop {
            if terminating() || (!self.started && interrupted()) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if self
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let result = if self.started {
                tty.write(remaining)
            } else if !foreground() {
                return Err(io::ErrorKind::Interrupted.into());
            } else {
                admit(&mut || tty.write(remaining))
            };
            match result {
                Ok(count) if count > 0 => {
                    self.false_ready = false;
                    // Before admission we can skip a busy tty. After a short write,
                    // the client needs time to drain the frame before output resumes.
                    self.started = true;
                    let now = Instant::now();
                    let finish_by = *self.finish_by.get_or_insert(now + self.limits.total);
                    self.deadline = Some((now + self.limits.stall).min(finish_by));
                    return Ok(count);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    let admission = self.limits.admission;
                    self.deadline
                        .get_or_insert_with(|| Instant::now() + admission);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    // Give the first nonblocking write a chance even if encoding or
                    // scheduling took longer than the tty backpressure budget.
                    let admission = self.limits.admission;
                    let until = *self
                        .deadline
                        .get_or_insert_with(|| Instant::now() + admission);
                    let interval = until
                        .saturating_duration_since(Instant::now())
                        .min(admission);
                    self.pause(interval)?;
                }
                result => return result,
            }
        }
    }

    /// End the unfinished frame with [`CANCEL_FRAME`].
    ///
    /// Waits as long as the tty needs: until it takes the bytes, the terminal
    /// would read anything else as part of the frame. A termination signal
    /// ends the wait at once, and so does a write error (the terminal is
    /// gone); both leave the output lost, so ede exits without writing to a
    /// terminal that may not drain.
    fn cancel(&mut self, terminating: &dyn Fn() -> bool) -> io::Result<()> {
        let mut tty = self.tty;
        let mut remaining = CANCEL_FRAME;
        while !remaining.is_empty() {
            if terminating() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            match tty.write(remaining) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(count) => {
                    self.false_ready = false;
                    remaining = &remaining[count..];
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.pause(SIGNAL_CHECK)?;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

/// Wait up to `interval` for `tty` to accept output; a signal ends the wait
/// early. Returns whether `poll` reported the descriptor (writable, hung up
/// or invalid) rather than timing out or being interrupted.
fn wait_writable(tty: &File, interval: Duration) -> io::Result<bool> {
    let mut fd = [PollFd::new(tty.as_fd(), PollFlags::POLLOUT)];
    let timeout = PollTimeout::try_from(interval).unwrap_or(PollTimeout::ZERO);
    match poll(&mut fd, timeout) {
        Ok(ready) => Ok(ready > 0),
        Err(nix::errno::Errno::EINTR) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Encode one OSC 52 frame without materializing the selection or frame in memory.
fn send_osc52(
    spool: &crate::spool::Spool,
    send: &mut dyn FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::io::Read;

    // Encode complete groups until the last block, so padding occurs only at the end.
    let mut input = [0; 12 * 1024];
    let mut encoded = [0; 16 * 1024];
    let mut reader = spool.reader();
    let mut remaining = spool.len;
    let mut first = true;
    while remaining > 0 {
        let count = remaining.min(input.len() as u64) as usize;
        reader.read_exact(&mut input[..count])?;
        let produced = STANDARD
            .encode_slice(&input[..count], &mut encoded)
            .map_err(io::Error::other)?;
        if first {
            send(b"\x1b]52;c;")?;
            first = false;
        }
        send(&encoded[..produced])?;
        remaining -= count as u64;
    }
    send(b"\x1b\\")
}

/// Output destination shared by terminal commands and the rendering backend.
pub(crate) struct TerminalOutput {
    tty: Option<File>,
    lost: Rc<Cell<bool>>,
}

impl Write for TerminalOutput {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.lost.get() {
            return Ok(buf.len());
        }
        match &mut self.tty {
            Some(out) => out.write(buf),
            None => io::stdout().write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.lost.get() {
            return Ok(());
        }
        match &mut self.tty {
            Some(out) => out.flush(),
            None => io::stdout().flush(),
        }
    }
}

/// Kernel geometry is local to this tty and requires no decoder round trip.
///
/// Returns `(columns, rows)`. Either may be zero: some terminals report no
/// cells while a window is being laid out, resized or minimized. Such a size
/// is passed on like any other, as the terminal-stdin path does, so the
/// layout draws nothing until the terminal has cells again; it must not end
/// the editor.
pub(crate) fn size_of(tty: &impl AsRawFd) -> io::Result<(u16, u16)> {
    use nix::libc;
    let mut size = libc::winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: the descriptor is borrowed and the kernel writes a winsize to live storage.
    if unsafe { libc::ioctl(tty.as_raw_fd(), libc::TIOCGWINSZ as _, &mut size) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((size.ws_col, size.ws_row))
}

impl TerminalDriver for UnixTerminal {
    /// Issue each command independently, so one write failure does not skip later cleanup.
    fn set(&mut self, mode: Mode, enabled: bool) -> io::Result<()> {
        if self.output_lost.get() && mode != Mode::Raw {
            return Ok(());
        }
        if mode == Mode::Raw
            && let Some(tty) = &self.tty
        {
            if enabled {
                let original = retry_interrupted(|| Ok(termios::tcgetattr(tty)?))?;
                let mut raw = original.clone();
                termios::cfmakeraw(&mut raw);
                self.raw = Some(original);
                retry_interrupted(|| Ok(termios::tcsetattr(tty, SetArg::TCSANOW, &raw)?))?;
            } else if let Some(original) = &self.raw {
                retry_interrupted(|| Ok(termios::tcsetattr(tty, SetArg::TCSANOW, original)?))?;
                self.raw = None;
            }
            return Ok(());
        }
        let mut out = self.output()?;
        match (mode, enabled) {
            (Mode::Raw, true) => retry_interrupted(terminal::enable_raw_mode),
            (Mode::Raw, false) => retry_interrupted(terminal::disable_raw_mode),
            (Mode::AlternateScreen, true) => execute!(out, terminal::EnterAlternateScreen),
            (Mode::AlternateScreen, false) => execute!(out, terminal::LeaveAlternateScreen),
            (Mode::HiddenCursor, true) => execute!(out, cursor::Hide),
            (Mode::HiddenCursor, false) => execute!(out, cursor::Show),
            (Mode::Mouse, true) => execute!(out, event::EnableMouseCapture),
            (Mode::Mouse, false) => execute!(out, event::DisableMouseCapture),
            (Mode::Paste, true) => execute!(out, event::EnableBracketedPaste),
            (Mode::Paste, false) => execute!(out, event::DisableBracketedPaste),
            (Mode::Focus, true) => execute!(out, event::EnableFocusChange),
            (Mode::Focus, false) => execute!(out, event::DisableFocusChange),
            (Mode::Keyboard, true) => execute!(
                out,
                event::PushKeyboardEnhancementFlags(
                    event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                )
            ),
            (Mode::Keyboard, false) => execute!(out, event::PopKeyboardEnhancementFlags),
        }
    }
    /// Query only; the sole input reader consumes any response asynchronously.
    fn query_keyboard(&mut self) -> io::Result<()> {
        let mut output = self.output()?;
        output.write_all(b"\x1b[?u")?;
        output.flush()
    }
    fn foreground(&self) -> bool {
        let group = self
            .tty
            .as_ref()
            .map_or_else(|| tcgetpgrp(io::stdin()), tcgetpgrp);
        getsid(None).is_ok_and(|session| session != getpid())
            && group.is_ok_and(|foreground| foreground == getpgrp())
            && getpgid(Some(getppid())).is_ok_and(|parent| parent != getpgrp())
    }
}

/// Run a terminal attribute call again for as long as a signal interrupts it.
///
/// A background ede that sets raw mode is stopped by SIGTTOU. Linux restarts
/// the call once `fg` continues the process, but macOS fails it with EINTR,
/// which would end ede at the moment it reaches the foreground. Setting the
/// same attributes again is harmless, and each retry needs a new signal, so
/// this cannot spin. Writes need no wrapper: `write_all` already retries.
fn retry_interrupted<T>(mut call: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match call() {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

/// Guard tracking attempted acquisition, including writes that may fail after partial output.
pub(crate) struct TerminalSession<D: TerminalDriver> {
    driver: D,
    acquired: Vec<Mode>,
    mouse: bool,
    keyboard: bool,
}

impl TerminalSession<UnixTerminal> {
    /// Send a copy between renders, with bounded buffering and a tty output deadline.
    pub(crate) fn clipboard(
        &mut self,
        transfer: &crate::editor::ClipboardTransfer,
        interrupted: impl Fn() -> bool,
        terminating: impl Fn() -> bool,
    ) -> ClipboardWrite {
        let Ok(tty) = self.driver.clipboard_output() else {
            return ClipboardWrite::Unavailable;
        };
        if let Some(outcome) = tmux::copy(transfer, &interrupted) {
            return outcome;
        }
        let mut frame = FrameWriter::new(&tty, FRAME_LIMITS);
        let mut cancel = FrameWriter::new(&tty, FRAME_LIMITS);
        self.write_clipboard(
            |send| send_osc52(&transfer.spool, send),
            |remaining| {
                frame.write(
                    remaining,
                    &mut |start| transfer.admit(start),
                    &|| tcgetpgrp(&tty) == Ok(getpgrp()),
                    &interrupted,
                    &terminating,
                )
            },
            || cancel.cancel(&terminating),
        )
    }

    fn write_clipboard(
        &mut self,
        send: impl FnOnce(&mut dyn FnMut(&[u8]) -> io::Result<()>) -> io::Result<()>,
        write: impl FnMut(&[u8]) -> io::Result<usize>,
        cancel: impl FnOnce() -> io::Result<()>,
    ) -> ClipboardWrite {
        let outcome = clipboard_frame(send, write, cancel);
        if outcome == ClipboardWrite::Lost {
            // The client may still be parsing OSC. Restore termios, but send no more frames.
            self.driver.output_lost.set(true);
        }
        outcome
    }

    /// An incomplete control sequence prevents further terminal text and mode commands.
    pub(crate) fn output_lost(&self) -> bool {
        self.driver.output_lost.get()
    }
}

impl<D: TerminalDriver> TerminalSession<D> {
    /// Borrow the device to construct the renderer and ingress handles.
    pub(crate) fn driver(&self) -> &D {
        &self.driver
    }
    /// Construct an inactive owner; construction itself has no terminal side effects.
    pub(crate) fn new(driver: D) -> Self {
        Self {
            driver,
            acquired: Vec::new(),
            mouse: true,
            keyboard: false,
        }
    }

    /// Acquire resources once. On any failure the caller or Drop must restore the guard.
    pub(crate) fn acquire(&mut self) -> io::Result<()> {
        if !self.acquired.is_empty() {
            return Err(io::Error::other("terminal session is already acquired"));
        }
        for mode in MODES {
            if mode == Mode::Mouse && !self.mouse {
                continue;
            }
            self.acquired.push(mode);
            self.driver.set(mode, true)?;
        }
        if self.keyboard {
            self.set_keyboard()?;
        }
        self.driver.query_keyboard()?;
        Ok(())
    }
    /// Acquire enhanced keyboard state only after a timely positive capability reply.
    pub(crate) fn set_keyboard(&mut self) -> io::Result<()> {
        self.keyboard = true;
        if !self.acquired.contains(&Mode::Keyboard) {
            self.acquired.push(Mode::Keyboard);
            self.driver.set(Mode::Keyboard, true)?;
        }
        Ok(())
    }
    /// Pause application mouse capture and preserve that preference across suspension.
    pub(crate) fn set_mouse(&mut self, enabled: bool) -> io::Result<()> {
        self.mouse = enabled;
        if enabled && !self.acquired.contains(&Mode::Mouse) {
            self.acquired.push(Mode::Mouse);
            self.driver.set(Mode::Mouse, true)?;
        } else if !enabled
            && let Some(index) = self.acquired.iter().position(|mode| *mode == Mode::Mouse)
        {
            self.driver.set(Mode::Mouse, false)?;
            self.acquired.remove(index);
        }
        Ok(())
    }

    /// Attempt every acquired restoration; preserve failed resources for a later retry.
    pub(crate) fn restore(&mut self) -> io::Result<()> {
        let mut errors = Vec::new();
        for index in (0..self.acquired.len()).rev() {
            let mode = self.acquired[index];
            match self.driver.set(mode, false) {
                Ok(()) => {
                    self.acquired.remove(index);
                }
                Err(error) => errors.push(format!("{mode:?}: {error}")),
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(io::Error::other(errors.join("; ")))
        }
    }

    /// Return to the shell before stopping. Reacquire only after SIGCONT resumes execution.
    pub(crate) fn suspend(&mut self) -> io::Result<bool> {
        if !self.driver.foreground() {
            return Ok(false);
        }
        self.restore()?;
        low_level::raise(SIGSTOP)?;
        self.acquire()?;
        Ok(true)
    }
}

impl<D: TerminalDriver> Drop for TerminalSession<D> {
    /// Best-effort fallback for unwinding; explicit restoration reports errors to the caller.
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

/// Validate without reading input, writing escapes, or changing terminal state.
pub(crate) fn validate() -> io::Result<()> {
    if !io::stdin().is_terminal() {
        return Err(io::Error::other(
            "interactive mode requires terminal stdin and stdout",
        ));
    }
    validate_output()
}

/// Check stdout and TERM before opening any private or terminal state.
pub(crate) fn validate_output() -> io::Result<()> {
    if !io::stdout().is_terminal() {
        return Err(io::Error::other(
            "interactive mode requires terminal stdout",
        ));
    }
    if env::var("TERM")
        .ok()
        .is_none_or(|term| term.trim().is_empty() || term.eq_ignore_ascii_case("dumb"))
    {
        return Err(io::Error::other(
            "a usable TERM value is required (not missing or dumb)",
        ));
    }
    Ok(())
}

/// Flags written by signal-safe handlers, consumed only by the application thread.
pub(crate) struct Signals {
    termination: Arc<AtomicUsize>,
    suspend: Arc<AtomicBool>,
    continued: Arc<AtomicBool>,
    cancel_paste: Arc<AtomicBool>,
    registrations: Vec<SigId>,
}

impl Signals {
    /// Register early, before acquisition or any future background threads.
    pub(crate) fn register() -> io::Result<Self> {
        let mut signals = Self {
            termination: Arc::new(AtomicUsize::new(0)),
            suspend: Arc::new(AtomicBool::new(false)),
            continued: Arc::new(AtomicBool::new(false)),
            cancel_paste: Arc::new(AtomicBool::new(false)),
            registrations: Vec::new(),
        };
        for signal in [SIGINT, SIGTERM, SIGHUP] {
            signals.registrations.push(flag::register_usize(
                signal,
                signals.termination.clone(),
                signal as usize,
            )?);
        }
        signals
            .registrations
            .push(flag::register(SIGTSTP, signals.suspend.clone())?);
        signals
            .registrations
            .push(flag::register(SIGCONT, signals.continued.clone())?);
        signals
            .registrations
            .push(flag::register(SIGUSR1, signals.cancel_paste.clone())?);
        // Where a limit on the size of files is set, this would end ede in the middle of
        // a write. So the write fails instead, and the user hears of it. The programs
        // that ede starts have the system's way again.
        signals
            .registrations
            .push(flag::register(SIGXFSZ, Arc::default())?);
        Ok(signals)
    }

    /// Termination takes precedence over suspension and ordinary input.
    pub(crate) fn termination(&self) -> Option<u8> {
        let signal = self.termination.swap(0, Ordering::Relaxed);
        (signal != 0).then_some(signal as u8)
    }

    /// Defer an unstarted clipboard frame to terminal lifecycle requests.
    pub(crate) fn output_interrupted(&self) -> bool {
        self.terminating()
            || self.suspend.load(Ordering::Relaxed)
            || self.continued.load(Ordering::Relaxed)
    }

    /// Check termination without consuming the signal needed for exit status.
    pub(crate) fn terminating(&self) -> bool {
        self.termination.load(Ordering::Relaxed) != 0
    }

    /// Take a requested job-control suspension.
    pub(crate) fn suspend_requested(&self) -> bool {
        self.suspend.swap(false, Ordering::Relaxed)
    }

    /// Take a continuation notification, including an externally stopped process resuming.
    pub(crate) fn continued(&self) -> bool {
        self.continued.swap(false, Ordering::Relaxed)
    }
    /// Take an out-of-band paste cancellation without decoding terminal payload bytes.
    pub(crate) fn cancel_paste_requested(&self) -> bool {
        self.cancel_paste.swap(false, Ordering::Relaxed)
    }
}

impl Drop for Signals {
    /// Unsubscribe our flags without altering another library's subscriptions.
    fn drop(&mut self) {
        for registration in self.registrations.drain(..) {
            low_level::unregister(registration);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, io::Read, rc::Rc};

    /// A terminal mode change that a signal interrupts is made again, as
    /// macOS reports when `fg` resumes an ede stopped by SIGTTOU while it
    /// set raw mode from the background; any other error ends the change.
    #[test]
    fn interrupted_mode_changes_are_retried() {
        let mut calls = 0;
        let result = retry_interrupted(|| {
            calls += 1;
            if calls < 3 {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                Ok(calls)
            }
        });
        assert_eq!(result.unwrap(), 3);
        let mut calls = 0;
        let result: io::Result<()> = retry_interrupted(|| {
            calls += 1;
            Err(io::ErrorKind::PermissionDenied.into())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(calls, 1);
        // nix reports the same interruption as `Errno::EINTR`.
        let mut calls = 0;
        retry_interrupted(|| {
            calls += 1;
            if calls == 1 {
                Err(io::Error::from(nix::errno::Errno::EINTR))
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(calls, 2);
    }

    /// A partial OSC cannot be followed by cursor cleanup, redraw, or late tty writes.
    #[test]
    fn osc52_streams_one_exact_frame_with_bounded_chunks() {
        use base64::{Engine, engine::general_purpose::STANDARD};

        let chunk = "界🙂abc\n".repeat(1_501);
        let mut spool = crate::spool::Spool::temporary();
        for _ in 0..32 {
            spool.append(chunk.as_bytes()).unwrap();
        }
        spool.append(b"!").unwrap();
        let mut frame = Vec::new();
        assert_eq!(
            clipboard_frame(
                |send| send_osc52(&spool, send),
                |bytes| {
                    assert!(bytes.len() <= 16 * 1024);
                    let count = bytes.len().min(777);
                    frame.extend_from_slice(&bytes[..count]);
                    Ok(count)
                },
                || panic!("a complete frame needs no cancellation"),
            ),
            ClipboardWrite::Sent
        );
        let payload = frame
            .strip_prefix(b"\x1b]52;c;")
            .unwrap()
            .strip_suffix(b"\x1b\\")
            .unwrap();
        let mut expected = chunk.repeat(32);
        expected.push('!');
        assert_eq!(STANDARD.decode(payload).unwrap(), expected.as_bytes());
    }

    #[test]
    fn incomplete_clipboard_frame_poisoned_output_includes_renderer_drop() {
        use ratatui::{Terminal, backend::CrosstermBackend};
        use std::os::unix::fs::FileExt;

        let sink = tempfile::tempfile().unwrap();
        let mut writer = sink.try_clone().unwrap();
        let mut session = TerminalSession::new(UnixTerminal {
            tty: Some(sink.try_clone().unwrap()),
            ..UnixTerminal::default()
        });
        let mut output = session.driver().output().unwrap();
        let mut renderer = Terminal::with_options(
            CrosstermBackend::new(session.driver().output().unwrap()),
            ratatui::TerminalOptions {
                viewport: ratatui::Viewport::Fixed(ratatui::layout::Rect::new(0, 0, 40, 8)),
            },
        )
        .unwrap();
        renderer.hide_cursor().unwrap();
        assert_eq!(
            session.write_clipboard(
                |send| send(b"\x1b]52;c;YWJj\x1b\\"),
                |bytes| {
                    if bytes.starts_with(b"\x1b]52;") {
                        writer.write(&bytes[..5])
                    } else {
                        Err(io::ErrorKind::BrokenPipe.into())
                    }
                },
                || Err(io::ErrorKind::BrokenPipe.into()),
            ),
            ClipboardWrite::Lost
        );
        let written = sink.metadata().unwrap().len();
        drop(renderer);
        output.write_all(b"never sent").unwrap();
        assert_eq!(
            sink.metadata().unwrap().len(),
            written,
            "poisoned tty emitted cleanup bytes"
        );
        let mut tail = [0; 5];
        sink.read_exact_at(&mut tail, written - 5).unwrap();
        assert_eq!(&tail, b"\x1b]52;");
    }

    /// The frame writer's limits shortened for tests.
    const TEST_LIMITS: FrameLimits = FrameLimits {
        admission: Duration::from_millis(25),
        stall: Duration::from_millis(150),
        total: Duration::from_secs(10),
    };

    /// A pty pair whose master is never read unless a test reads it, with a
    /// nonblocking writer on the slave, like ede's clipboard descriptor.
    fn stalled_pty() -> (File, File) {
        let pty = nix::pty::openpty(None, None).unwrap();
        let master = File::from(pty.master);
        nix::fcntl::fcntl(
            &master,
            nix::fcntl::FcntlArg::F_SETFL(nix::fcntl::OFlag::O_NONBLOCK),
        )
        .unwrap();
        let slave = File::from(pty.slave);
        // Raw output, so the bytes arrive unchanged.
        let mut attributes = termios::tcgetattr(&slave).unwrap();
        termios::cfmakeraw(&mut attributes);
        termios::tcsetattr(&slave, SetArg::TCSANOW, &attributes).unwrap();
        nix::fcntl::fcntl(
            &slave,
            nix::fcntl::FcntlArg::F_SETFL(nix::fcntl::OFlag::O_NONBLOCK),
        )
        .unwrap();
        (master, slave)
    }

    /// A terminal may report no rows or columns; that is a size, not an
    /// error, so a piped-stdin session keeps running through it.
    #[test]
    fn a_terminal_without_cells_reports_a_zero_size() {
        for (columns, rows) in [(0, 0), (80, 0), (0, 24), (1, 1), (80, 24)] {
            let size = nix::pty::Winsize {
                ws_row: rows,
                ws_col: columns,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            let pty = nix::pty::openpty(Some(&size), None).unwrap();
            assert_eq!(size_of(&pty.slave).unwrap(), (columns, rows));
        }
        let file = tempfile::tempfile().unwrap();
        assert!(size_of(&file).is_err(), "a regular file has no size");
    }

    /// Write to `slave` until it accepts nothing more.
    fn fill(mut slave: &File) {
        let chunk = [b'A'; 4096];
        let mut idle = 0;
        while idle < 20 {
            match slave.write(&chunk) {
                Ok(_) => idle = 0,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    idle += 1;
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(error) => panic!("fill: {error}"),
            }
        }
    }

    /// Everything `master` holds now, waiting until a read finds nothing.
    fn read_all(mut master: &File) -> Vec<u8> {
        let mut all = Vec::new();
        let mut bytes = [0; 8192];
        let mut idle = 0;
        while idle < 20 {
            match master.read(&mut bytes) {
                Ok(0) => break,
                Ok(count) => {
                    all.extend_from_slice(&bytes[..count]);
                    idle = 0;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    idle += 1;
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("read: {error}"),
            }
        }
        all
    }

    fn admit_directly(start: &mut dyn FnMut() -> io::Result<usize>) -> io::Result<usize> {
        start()
    }

    /// D5: once a frame has started, a tty that accepts nothing for the stall
    /// limit ends the frame with `TimedOut`, and not before.
    #[test]
    fn a_started_frame_times_out_when_the_tty_stops_reading() {
        let (_master, slave) = stalled_pty();
        let mut writer = FrameWriter::new(&slave, TEST_LIMITS);
        let chunk = [b'x'; 16 * 1024];
        let started = Instant::now();
        let mut last_progress = started;
        let error = loop {
            // The writer restarts its stall clock at some point inside the
            // call that made progress, so the call's start is a safe lower
            // bound; a time taken after it returns can be late under load.
            let called = Instant::now();
            match writer.write(&chunk, &mut admit_directly, &|| true, &|| false, &|| false) {
                Ok(count) => {
                    assert!(count > 0);
                    last_progress = called;
                }
                Err(error) => break error,
            }
        };
        assert!(writer.started);
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(last_progress.elapsed() >= TEST_LIMITS.stall);
        // The stall ended it, not the total limit.
        let elapsed = started.elapsed();
        assert!(elapsed < TEST_LIMITS.total, "{elapsed:?}");
    }

    /// D5: a started frame that keeps moving, but too slowly, ends at the
    /// total limit.
    #[test]
    fn a_slow_frame_times_out_at_the_total_limit() {
        let (master, slave) = stalled_pty();
        // The stall limit is out of reach, so only the total limit can end it.
        let limits = FrameLimits {
            stall: Duration::from_secs(30),
            total: Duration::from_millis(400),
            ..TEST_LIMITS
        };
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut master = &master;
                let mut bytes = [0; 256];
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let _ = master.read(&mut bytes);
                    std::thread::sleep(Duration::from_millis(10));
                }
            })
        };
        let mut writer = FrameWriter::new(&slave, limits);
        let chunk = [b'x'; 16 * 1024];
        let started = Instant::now();
        let error = loop {
            match writer.write(&chunk, &mut admit_directly, &|| true, &|| false, &|| false) {
                Ok(_) => {}
                Err(error) => break error,
            }
        };
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        reader.join().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        let elapsed = started.elapsed();
        assert!(elapsed >= limits.total, "{elapsed:?}");
        assert!(
            elapsed < limits.total + Duration::from_secs(5),
            "{elapsed:?}"
        );
    }

    /// Before its first byte, a frame is skipped on a job-control signal, on
    /// termination and when the tty is not in the foreground, without writing.
    #[test]
    fn an_unstarted_frame_is_skipped_on_interruption_or_background() {
        let (master, slave) = stalled_pty();
        type Check = &'static dyn Fn() -> bool;
        let cases: [(Check, Check, Check); 3] = [
            (&|| true, &|| true, &|| false),
            (&|| true, &|| false, &|| true),
            (&|| false, &|| false, &|| false),
        ];
        for (foreground, interrupted, terminating) in cases {
            let mut writer = FrameWriter::new(&slave, TEST_LIMITS);
            let mut admitted = false;
            let error = writer
                .write(
                    b"frame",
                    &mut |start| {
                        admitted = true;
                        start()
                    },
                    foreground,
                    interrupted,
                    terminating,
                )
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Interrupted);
            assert!(!admitted && !writer.started);
        }
        assert!(read_all(&master).is_empty());
    }

    /// A tty that is already full delays the first byte only for the short
    /// admission limit; the frame is then skipped, never started.
    #[test]
    fn a_busy_tty_skips_the_frame_after_the_admission_limit() {
        let (_master, slave) = stalled_pty();
        fill(&slave);
        let mut writer = FrameWriter::new(&slave, TEST_LIMITS);
        let started = Instant::now();
        let error = writer
            .write(b"frame", &mut admit_directly, &|| true, &|| false, &|| {
                false
            })
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(!writer.started);
        assert!(started.elapsed() >= TEST_LIMITS.admission);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    /// D5: cancelling waits for a full tty to read again, then ends the open
    /// control string with CAN and ST.
    #[test]
    fn cancelling_waits_for_the_tty_and_ends_the_frame() {
        let (master, slave) = stalled_pty();
        fill(&slave);
        let drained = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            let output = read_all(&master);
            (master, output)
        });
        let mut writer = FrameWriter::new(&slave, TEST_LIMITS);
        let started = Instant::now();
        writer.cancel(&|| false).unwrap();
        assert!(started.elapsed() >= Duration::from_millis(250));
        let (master, mut output) = drained.join().unwrap();
        output.extend(read_all(&master));
        // CAN aborts the string in VT parsers; ST ends it in one that
        // ignores CAN there.
        assert!(
            output.ends_with(b"\x18\x1b\\"),
            "{:?}",
            &output[output.len().saturating_sub(8)..]
        );
        assert!(
            output[..output.len() - CANCEL_FRAME.len()]
                .iter()
                .all(|&byte| byte == b'A')
        );
    }

    /// A tty alias can report readiness that the next write refuses
    /// (`/dev/tty` on some systems). Waiting to cancel on such a tty sleeps
    /// between attempts instead of spinning: wakeups stay bounded by the
    /// signal-check interval.
    #[test]
    fn cancelling_on_a_tty_that_falsely_reports_readiness_does_not_spin() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static WAITS: AtomicUsize = AtomicUsize::new(0);
        fn always_ready(_: &File, _: Duration) -> io::Result<bool> {
            WAITS.fetch_add(1, Ordering::Relaxed);
            Ok(true)
        }
        let (_master, slave) = stalled_pty();
        fill(&slave);
        let mut writer = FrameWriter::new(&slave, TEST_LIMITS);
        writer.wait = always_ready;
        let window = Duration::from_millis(500);
        let terminate_at = Instant::now() + window;
        let error = writer
            .cancel(&|| Instant::now() >= terminate_at)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        // One wake per signal check after each sleep, with room for timing.
        let bound = 2 * (window.as_millis() / SIGNAL_CHECK.as_millis()) as usize + 4;
        let waits = WAITS.load(Ordering::Relaxed);
        assert!(waits <= bound, "{waits} waits in {window:?}");
    }

    /// D5: a termination signal ends the wait to cancel on a tty that stays
    /// full, so ede can exit with the signal's status.
    #[test]
    fn cancelling_gives_up_on_termination_while_the_tty_is_full() {
        let (_master, slave) = stalled_pty();
        fill(&slave);
        let mut writer = FrameWriter::new(&slave, TEST_LIMITS);
        let terminate_at = Instant::now() + Duration::from_millis(200);
        let error = writer
            .cancel(&|| Instant::now() >= terminate_at)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        assert!(Instant::now() >= terminate_at);
        assert!(Instant::now() < terminate_at + Duration::from_secs(5));
    }

    /// A frame that fails after its first byte is cancelled and reported as
    /// such; only a failed cancellation loses the output. A frame that fails
    /// before its first byte needs no cancellation.
    #[test]
    fn a_failed_started_frame_is_cancelled_or_lost() {
        let failing_after = |written: &mut Vec<u8>, limit: usize, bytes: &[u8]| {
            if written.len() >= limit {
                Err(io::Error::from(io::ErrorKind::TimedOut))
            } else {
                written.extend_from_slice(bytes);
                Ok(bytes.len())
            }
        };
        let mut written = Vec::new();
        let mut cancelled = false;
        assert_eq!(
            clipboard_frame(
                |send| {
                    send(b"\x1b]52;c;")?;
                    send(b"payload")
                },
                |bytes| failing_after(&mut written, 1, bytes),
                || {
                    cancelled = true;
                    Ok(())
                },
            ),
            ClipboardWrite::Cancelled
        );
        assert!(cancelled);
        let mut written = Vec::new();
        assert_eq!(
            clipboard_frame(
                |send| {
                    send(b"\x1b]52;c;")?;
                    send(b"payload")
                },
                |bytes| failing_after(&mut written, 1, bytes),
                || Err(io::ErrorKind::Interrupted.into()),
            ),
            ClipboardWrite::Lost
        );
        let mut written = Vec::new();
        assert_eq!(
            clipboard_frame(
                |send| send(b"\x1b]52;c;"),
                |bytes| failing_after(&mut written, 0, bytes),
                || panic!("nothing was sent, so nothing is cancelled"),
            ),
            ClipboardWrite::Unavailable
        );
    }

    /// Shared trace survives Drop so tests can inspect unwind restoration.
    type Trace = Rc<RefCell<Vec<(Mode, bool)>>>;

    /// Inject a single setup or cleanup failure after recording the attempted side effect.
    struct Driver {
        trace: Trace,
        fail: Option<(Mode, bool)>,
    }

    impl TerminalDriver for Driver {
        /// Simulate partially applied operations as well as successful ones.
        fn set(&mut self, mode: Mode, enabled: bool) -> io::Result<()> {
            self.trace.borrow_mut().push((mode, enabled));
            if self.fail == Some((mode, enabled)) {
                self.fail = None;
                Err(io::Error::other("injected failure"))
            } else {
                Ok(())
            }
        }
    }

    /// Every failed acquisition rolls back even its possibly partial final operation.
    #[test]
    fn partial_setup_and_idempotent_cleanup() {
        for (index, mode) in MODES.iter().enumerate() {
            let trace = Trace::default();
            let mut session = TerminalSession::new(Driver {
                trace: trace.clone(),
                fail: Some((*mode, true)),
            });
            assert!(session.acquire().is_err());
            session.restore().unwrap();
            let count = trace.borrow().len();
            session.restore().unwrap();
            assert_eq!(trace.borrow().len(), count);
            let restored: Vec<_> = trace
                .borrow()
                .iter()
                .filter(|(_, enabled)| !enabled)
                .map(|(mode, _)| *mode)
                .collect();
            assert_eq!(
                restored,
                MODES[..=index].iter().rev().copied().collect::<Vec<_>>()
            );
        }
    }

    /// A cleanup error must not prevent restoring raw mode and other later resources.
    #[test]
    fn cleanup_continues_and_retries_failed_resource() {
        let trace = Trace::default();
        let mut session = TerminalSession::new(Driver {
            trace: trace.clone(),
            fail: Some((Mode::Mouse, false)),
        });
        session.acquire().unwrap();
        assert!(session.restore().is_err());
        assert!(trace.borrow().contains(&(Mode::Raw, false)));
        assert_eq!(session.acquired, [Mode::Mouse]);
        session.restore().unwrap();
        assert!(session.acquired.is_empty());
    }

    /// Dynamic keyboard/capture resources restore independently and preserve user choices on re-entry.
    #[test]
    fn enhanced_modes_and_paused_capture_survive_reentry() {
        let trace = Trace::default();
        let mut session = TerminalSession::new(Driver {
            trace: trace.clone(),
            fail: None,
        });
        session.acquire().unwrap();
        session.set_keyboard().unwrap();
        session.set_mouse(false).unwrap();
        session.restore().unwrap();
        let before = trace.borrow().len();
        session.acquire().unwrap();
        assert!(trace.borrow()[before..].contains(&(Mode::Keyboard, true)));
        assert!(!trace.borrow()[before..].contains(&(Mode::Mouse, true)));
        session.restore().unwrap();
        assert_eq!(
            trace
                .borrow()
                .iter()
                .filter(|entry| **entry == (Mode::Keyboard, false))
                .count(),
            2
        );
        let mut session = TerminalSession::new(Driver {
            trace: trace.clone(),
            fail: Some((Mode::Keyboard, true)),
        });
        session.acquire().unwrap();
        assert!(session.set_keyboard().is_err());
        session.restore().unwrap();
        assert!(session.acquired.is_empty());
    }

    /// Read/draw failures return through the guard, while unwinding uses the same Drop fallback.
    #[test]
    fn errors_and_unwind_restore_every_resource() {
        for panic in [false, true] {
            let trace = Trace::default();
            let result =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> io::Result<()> {
                    let mut session = TerminalSession::new(Driver {
                        trace: trace.clone(),
                        fail: None,
                    });
                    session.acquire()?;
                    if panic {
                        panic!("injected draw panic");
                    }
                    Err(io::Error::other("injected read error"))
                }));
            assert!(result.is_err() || result.unwrap().is_err());
            let restored: Vec<_> = trace
                .borrow()
                .iter()
                .filter(|(_, enabled)| !enabled)
                .map(|(mode, _)| *mode)
                .collect();
            assert_eq!(restored, MODES.into_iter().rev().collect::<Vec<_>>());
        }
    }
}
