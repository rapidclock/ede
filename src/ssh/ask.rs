//! The questions of `ssh`, and how they reach ede.
//!
//! `ssh` has no terminal when ede starts it. For every question it runs the
//! program in `SSH_ASKPASS` instead, which is ede itself. Started like this,
//! ede is only a [`helper`]: it sends the question to the ede that started
//! `ssh`, waits, and prints the answer, which `ssh` reads.
//!
//! The ede that started `ssh` listens on a socket in its ssh folder. It
//! answers only a program that names the token of a login that is running, and
//! that descends from the `ssh` of that login: the token alone, which another
//! program could have read, gives nobody a password.
//!
//! On the socket each side sends one frame, a length of four bytes and then:
//!
//! - the helper: the token, one byte for the kind of question, the question;
//! - ede: one byte that says whether there is an answer, then the answer.

use super::{
    folder::{Folder, Written},
    pipe::{self, Wake},
    process::Process,
    secret::{self, Secret},
};
use nix::{libc, poll::PollFlags, unistd::getuid};
use std::{
    collections::HashMap,
    env,
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{
            ffi::OsStrExt,
            net::{UnixListener, UnixStream},
        },
    },
    path::Path,
    process::Command,
    sync::{Arc, Mutex, MutexGuard, mpsc::Sender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Tells the helper where the socket is.
const SOCKET: &str = "EDE_SSH_ASK";
/// Tells the helper which login it belongs to.
const TOKEN: &str = "EDE_SSH_ASK_TOKEN";
/// How `ssh` tells the program the kind of some questions.
const PROMPT: &str = "SSH_ASKPASS_PROMPT";
/// The hexadecimal digits of a token.
const TOKEN_DIGITS: usize = 32;
/// The largest frame.
const FRAME: usize = 16 * 1024;
/// How long a helper can take to send its question.
const LIMIT: Duration = Duration::from_secs(5);
/// How many helpers can be sending at a time. More are turned away.
const SENDING: usize = 64;
/// How far above a helper the `ssh` of the login is looked for.
const GENERATIONS: usize = 32;

const ANSWER: u8 = 0;
const REFUSAL: u8 = 1;
/// What ede sends once it knows who asks. After that the helper hides, which
/// ede could not look through where users do not see the programs of others.
const KNOWN: u8 = b'k';

/// What `ssh` said about the kind of its question.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Prompt {
    /// Nothing, which is the case for all questions with a typed answer.
    Text,
    /// A question to be answered with yes or no.
    Confirm,
    /// No question, but a notice that `ssh` takes away by itself.
    Notice,
}

/// What kind of question it is, which decides how ede asks it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Class {
    /// Something that needs no answer, such as touching a key.
    Notice,
    /// Yes or no.
    Confirm,
    /// The user's password on a server.
    Password,
    /// The passphrase of a key on this computer.
    Passphrase,
    /// Whether to trust a server that is not known yet.
    NewServer,
    /// Anything else, among it every other question that a server wrote.
    Other,
}

/// Tell the kind of question from its text, because `ssh` does not say it.
pub(crate) fn class(prompt: Prompt, text: &str) -> Class {
    match prompt {
        Prompt::Notice => return Class::Notice,
        Prompt::Confirm => return Class::Confirm,
        Prompt::Text => {}
    }
    // The server wrote what comes after `(user@host) `, which `ssh` puts in
    // front. Whatever it says, it is never taken for a question of `ssh`.
    if let Some(rest) = text.strip_prefix('(') {
        let words = rest
            .split_once(") ")
            .filter(|(who, _)| who.contains('@') && !who.contains(char::is_whitespace));
        return match words {
            Some((_, "Password:" | "Password: ")) => Class::Password,
            _ => Class::Other,
        };
    }
    if text.starts_with("The authenticity of host ")
        || text == "Please type 'yes', 'no' or the fingerprint: "
        || text == "Please type 'yes' or 'no': "
    {
        Class::NewServer
    } else if text.starts_with("Enter passphrase for ") {
        Class::Passphrase
    } else if text.ends_with("'s password: ") {
        Class::Password
    } else {
        Class::Other
    }
}

/// A question of a program that belongs to the login. Dropping it refuses it.
#[derive(Debug)]
pub(crate) struct Asked {
    pub prompt: Prompt,
    pub text: String,
    /// The process that asks. It is the `ssh` of the login itself or, for
    /// example, that of a jump host, which the former has started.
    pub from: u32,
    helper: UnixStream,
}

impl Asked {
    /// Whether the helper has gone, so that nobody waits for an answer.
    pub(crate) fn is_gone(&self) -> bool {
        pipe::is_closed(&self.helper)
    }

    /// The socket, to wait until the helper goes.
    pub(crate) fn helper(&self) -> &UnixStream {
        &self.helper
    }

    /// Give this answer. This never waits, because the caller holds the vault,
    /// which the interface needs too. Only [`KNOWN`] was sent to the helper
    /// before, and its socket has room for the longest answer.
    pub(crate) fn answer(self, text: &str) -> io::Result<()> {
        let length = u32::try_from(text.len() + 1).unwrap_or(u32::MAX);
        let mut head = [0; 5];
        head[..4].copy_from_slice(&length.to_be_bytes());
        head[4] = ANSWER;
        pipe::send(&self.helper, &head, Duration::ZERO)?;
        // From where it is kept into the socket, without another copy.
        pipe::send(&self.helper, text.as_bytes(), Duration::ZERO)
    }

    /// Give this answer, which leaves the vault only here.
    pub(crate) fn answer_secret(self, secret: &Secret) -> io::Result<()> {
        secret.read(|text| self.answer(text))
    }

    /// Say no. `ssh` can ask again.
    pub(crate) fn refuse(self) {
        let _ = pipe::send(&self.helper, &[0, 0, 0, 1, REFUSAL], Duration::ZERO);
    }
}

/// Where the questions of this Instance's logins arrive. Clones share it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Desk(Arc<Mutex<State>>);

#[derive(Debug, Default)]
struct State {
    /// The logins that are running, by token.
    logins: HashMap<String, Login>,
    /// Made when it is first needed.
    socket: Option<Socket>,
}

#[derive(Debug)]
struct Socket {
    name: Written,
    listens: JoinHandle<()>,
    /// The thread that listens ends when this is dropped.
    _open: UnixStream,
}

#[derive(Debug)]
struct Login {
    /// The process id of the login's `ssh`.
    ssh: u32,
    to: Sender<Asked>,
    wake: Wake,
}

/// The right to ask, for the time of one login.
#[derive(Debug)]
pub(super) struct Ticket {
    desk: Desk,
    token: String,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.desk.state().logins.remove(&self.token);
    }
}

impl Desk {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|lock| lock.into_inner())
    }

    /// Start `ssh` so that its questions, and those of the programs it starts,
    /// arrive at `to` while the ticket is held. `program` is ede.
    pub(super) fn start(
        &self,
        mut ssh: Command,
        program: &Path,
        folder: &Folder,
        to: Sender<Asked>,
        wake: Wake,
    ) -> io::Result<(Process, Ticket)> {
        let token = random()?;
        let mut state = self.state();
        let is_there =
            |socket: &Socket| socket.name.path().exists() && !socket.listens.is_finished();
        if !state.socket.as_ref().is_some_and(is_there) {
            state.socket = Some(self.listen(folder)?);
        }
        let socket = state.socket.as_ref().expect("made above");
        ssh.env("SSH_ASKPASS", program)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env_remove(PROMPT)
            .env(SOCKET, socket.name.path())
            .env(TOKEN, &token);
        // A helper that is quicker than this thread waits for the state, and
        // finds the login in it.
        let ssh = Process::start(&mut ssh)?;
        let login = Login {
            ssh: ssh.child.id(),
            to,
            wake,
        };
        state.logins.insert(token.clone(), login);
        drop(state);
        let desk = self.clone();
        Ok((ssh, Ticket { desk, token }))
    }

    fn listen(&self, folder: &Folder) -> io::Result<Socket> {
        let (name, listener) = folder.socket()?;
        listener.set_nonblocking(true)?;
        let (open, ends) = UnixStream::pair()?;
        // The thread does not keep the state, or it would never end.
        let state = Arc::downgrade(&self.0);
        let listens = thread::Builder::new()
            .name("ede-ssh-ask".into())
            .spawn(move || {
                receive(&listener, &ends, |helper, request| {
                    if let Some(state) = state.upgrade() {
                        Self(state).pass_on(helper, request);
                    }
                });
            })?;
        Ok(Socket {
            name,
            listens,
            _open: open,
        })
    }

    /// Hand a question to the login it belongs to. Everything else is closed
    /// without a word.
    fn pass_on(&self, helper: UnixStream, request: &[u8]) {
        let Some((token, rest)) = request.split_at_checked(TOKEN_DIGITS) else {
            return;
        };
        let Some((kind, question)) = rest.split_first() else {
            return;
        };
        let prompt = match kind {
            0 => Prompt::Text,
            1 => Prompt::Confirm,
            2 => Prompt::Notice,
            _ => return,
        };
        let state = self.state();
        let login = std::str::from_utf8(token)
            .ok()
            .and_then(|token| state.logins.get(token));
        let Some(login) = login else {
            return;
        };
        let Some(from) = asker(&helper, login.ssh) else {
            return;
        };
        if pipe::send(&helper, &[KNOWN], Duration::ZERO).is_err() {
            return;
        }
        let asked = Asked {
            prompt,
            text: String::from_utf8_lossy(question).into_owned(),
            from,
            helper,
        };
        if login.to.send(asked).is_ok() {
            login.wake.wake();
        }
    }

    /// Stop listening. The logins have ended before.
    pub(crate) fn close(&self) {
        self.state().socket = None;
    }
}

/// A helper that has not sent all of its frame.
struct Sending {
    helper: UnixStream,
    received: Vec<u8>,
    until: Instant,
}

/// Take questions until `ends` is closed.
fn receive(listener: &UnixListener, ends: &UnixStream, mut pass_on: impl FnMut(UnixStream, &[u8])) {
    let mut sending: Vec<Sending> = Vec::new();
    loop {
        let mut pipes = vec![
            (ends.as_fd(), PollFlags::POLLIN),
            (listener.as_fd(), PollFlags::POLLIN),
        ];
        pipes.extend(
            sending
                .iter()
                .map(|one| (one.helper.as_fd(), PollFlags::POLLIN)),
        );
        let next = sending.iter().map(|one| one.until).min();
        let happened = pipe::wait(
            &pipes,
            next.map(|until| until.saturating_duration_since(Instant::now())),
        );
        if happened[0] {
            return;
        }
        let mut index = 2;
        let mut whole = Vec::new();
        sending.retain_mut(|one| {
            index += 1;
            if !happened[index - 1] {
                return Instant::now() < one.until;
            }
            match one.read() {
                Ok(false) => true,
                Ok(true) => {
                    whole.push((one.helper.try_clone(), std::mem::take(&mut one.received)));
                    false
                }
                Err(_) => false,
            }
        });
        for (helper, request) in whole {
            if let Ok(helper) = helper {
                pass_on(helper, &request[4..]);
            }
        }
        if happened[1]
            && let Ok((helper, _)) = listener.accept()
            && sending.len() < SENDING
            && helper.set_nonblocking(true).is_ok()
        {
            sending.push(Sending {
                helper,
                received: Vec::new(),
                until: Instant::now() + LIMIT,
            });
        }
    }
}

impl Sending {
    /// Read what is there. True when the frame is whole.
    fn read(&mut self) -> io::Result<bool> {
        loop {
            let whole = match self.received.first_chunk() {
                Some(length) => 4 + u32::from_be_bytes(*length) as usize,
                None => 4,
            };
            if whole > 4 + FRAME {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let missing = whole - self.received.len();
            if missing == 0 {
                return Ok(true);
            }
            let mut buffer = vec![0; missing];
            match (&self.helper).read(&mut buffer) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(count) => self.received.extend_from_slice(&buffer[..count]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }
}

/// The process that started the helper at the other end, when the helper runs
/// as this user and descends from the process `ssh`.
fn asker(helper: &UnixStream, ssh: u32) -> Option<u32> {
    let (user, helper) = peer(helper)?;
    if user != getuid().as_raw() {
        return None;
    }
    let first = parent(helper)?;
    let mut above = first;
    for _ in 0..GENERATIONS {
        if above == ssh {
            return Some(first);
        }
        above = parent(above).filter(|parent| *parent > 1)?;
    }
    None
}

/// The user and the process at the other end of a socket.
#[cfg(target_os = "linux")]
fn peer(socket: &UnixStream) -> Option<(u32, u32)> {
    let peer: libc::ucred = property(socket, libc::SOL_SOCKET, libc::SO_PEERCRED)?;
    Some((peer.uid, u32::try_from(peer.pid).ok()?))
}

/// The user and the process at the other end of a socket.
#[cfg(target_os = "macos")]
fn peer(socket: &UnixStream) -> Option<(u32, u32)> {
    let user: libc::xucred = property(socket, libc::SOL_LOCAL, libc::LOCAL_PEERCRED)?;
    let process: libc::pid_t = property(socket, libc::SOL_LOCAL, libc::LOCAL_PEERPID)?;
    let is_known = user.cr_version == libc::XUCRED_VERSION;
    is_known.then_some((user.cr_uid, u32::try_from(process).ok()?))
}

/// Read a property of a socket. `T` is the plain C record that the system
/// has for it.
fn property<T>(socket: &UnixStream, level: libc::c_int, name: libc::c_int) -> Option<T> {
    let mut value = std::mem::MaybeUninit::<T>::uninit();
    let mut size = size_of::<T>() as libc::socklen_t;
    // SAFETY: the record has the size that is given, and is read only when
    // the call has filled all of it.
    unsafe {
        let result = libc::getsockopt(
            socket.as_raw_fd(),
            level,
            name,
            value.as_mut_ptr().cast(),
            &raw mut size,
        );
        (result == 0 && size as usize == size_of::<T>()).then(|| value.assume_init())
    }
}

/// The process that started `process`.
#[cfg(target_os = "linux")]
fn parent(process: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{process}/stat")).ok()?;
    // `PID (NAME) STATE PARENT …`, where the name can hold anything.
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_ascii_whitespace().nth(1)?.parse().ok()
}

/// The process that started `process`.
#[cfg(target_os = "macos")]
fn parent(process: u32) -> Option<u32> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: the record has the size that is given, and is read only when
    // the call has filled all of it.
    unsafe {
        let count = libc::proc_pidinfo(
            i32::try_from(process).ok()?,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        );
        (count == size).then(|| info.assume_init().pbi_ppid)
    }
}

/// 32 random hexadecimal digits.
pub(super) fn random() -> io::Result<String> {
    let mut bytes = [0; TOKEN_DIGITS / 2];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Be the helper of `ssh`, when ede was started as one: with both variables
/// and one argument, the question. The result is the exit status.
///
/// Otherwise ede starts as usual, and this returns nothing. Neither variable
/// is then left for the programs that ede starts.
pub fn helper(arguments: &[OsString]) -> Option<u8> {
    let (socket, token) = (env::var_os(SOCKET), env::var_os(TOKEN));
    if let (Some(socket), Some(token), [question]) = (&socket, &token, arguments) {
        return Some(match ask(Path::new(socket), token, question) {
            Ok(()) => 0,
            Err(_) => 1,
        });
    }
    if socket.is_some() || token.is_some() {
        // SAFETY: this is the start of the program. There is no other thread.
        unsafe {
            env::remove_var(SOCKET);
            env::remove_var(TOKEN);
        }
    }
    None
}

/// Send the question, and print the answer.
fn ask(socket: &Path, token: &OsStr, question: &OsStr) -> io::Result<()> {
    let kind = match env::var_os(PROMPT) {
        Some(prompt) if prompt == "confirm" => 1,
        Some(prompt) if prompt == "none" => 2,
        _ => 0,
    };
    let mut frame = vec![0; 4];
    frame.extend_from_slice(token.as_bytes());
    frame.push(kind);
    frame.extend_from_slice(question.as_bytes());
    let length = u32::try_from(frame.len() - 4).map_err(io::Error::other)?;
    frame[..4].copy_from_slice(&length.to_be_bytes());
    let mut ede = UnixStream::connect(socket)?;
    pipe::send(&ede, &frame, LIMIT)?;
    // Before the answer is in this process, and after ede has looked at it.
    ede.read_exact(&mut [0])?;
    secret::hide();

    let mut head = [0; 5];
    ede.read_exact(&mut head)?;
    let [length @ .., kind] = head;
    let length = u32::from_be_bytes(length) as usize;
    if kind != ANSWER || !(1..=secret::BYTES + 1).contains(&length) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // One buffer, with room for the line break, written with one call.
    let mut answer = [0; secret::BYTES + 1];
    let answer = &mut answer[..length];
    let (text, end) = answer.split_at_mut(length - 1);
    end[0] = b'\n';
    let result = ede
        .read_exact(text)
        .and_then(|()| pipe::send(io::stdout(), answer, LIMIT));
    secret::wipe(answer);
    result
}

#[cfg(test)]
mod tests {
    use super::super::{pipe::Woken, secret::Vault, tests::Fixture};
    use super::*;
    use crate::test_support::{deadline, timeout};
    use nix::unistd::Pid;
    use std::{
        fs,
        process::{Output, Stdio},
        sync::mpsc::{Receiver, channel},
    };

    /// Not a test by itself. The script of [`Fixture::helper`] starts the test
    /// program with this one test, to be ede's helper.
    #[test]
    fn be_the_helper() {
        let Some(question) = env::var_os("EDE_TEST_QUESTION") else {
            return;
        };
        // SAFETY: the script opened it for the answer.
        let answer = unsafe { std::os::fd::BorrowedFd::borrow_raw(3) };
        nix::unistd::dup2_stdout(answer).unwrap();
        std::process::exit(helper(&[question]).map_or(9, i32::from));
    }

    /// A desk, and one login on it whose `ssh` is a shell script.
    struct Asking {
        fixture: Fixture,
        folder: Folder,
        desk: Desk,
        questions: Receiver<Asked>,
        _woken: Woken,
        ssh: Process,
        ticket: Ticket,
    }

    impl Asking {
        /// `script` finds the test's folder in `$1`.
        fn start(script: &str) -> Self {
            let fixture = Fixture::with("ssh");
            let folder = fixture.ssh().0.folder.clone();
            let desk = Desk::default();
            let (to, questions) = channel();
            let (wake, woken) = Wake::new().unwrap();
            let mut ssh = Command::new("sh");
            ssh.args(["-c", script, "sh"]).arg(fixture.root());
            let (ssh, ticket) = desk
                .start(ssh, &fixture.helper(), &folder, to, wake)
                .unwrap();
            Self {
                fixture,
                folder,
                desk,
                questions,
                _woken: woken,
                ssh,
                ticket,
            }
        }

        fn next(&self) -> Asked {
            self.questions.recv_timeout(timeout()).expect("a question")
        }

        /// What the script has written to this file at its end.
        fn read(&mut self, name: &str) -> String {
            self.ssh.end(timeout(), || {});
            fs::read_to_string(self.fixture.root().join(name)).unwrap()
        }

        fn socket(&self) -> std::path::PathBuf {
            let state = self.desk.state();
            state.socket.as_ref().unwrap().name.path().to_owned()
        }

        /// The helper, started by this test and not by the script. Nobody must
        /// hear its question.
        #[track_caller]
        fn run(&self, token: &str, question: &str) -> Output {
            let mut helper = Command::new(self.fixture.helper())
                .arg(question)
                .env(SOCKET, self.socket())
                .env(TOKEN, token)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let until = deadline();
            while helper.try_wait().unwrap().is_none() {
                assert!(self.questions.try_recv().is_err(), "it was heard");
                assert!(Instant::now() < until);
                thread::sleep(Duration::from_millis(1));
            }
            helper.wait_with_output().unwrap()
        }
    }

    #[test]
    fn an_answer_is_one_line_and_a_refusal_is_a_status() {
        let mut asking = Asking::start(
            "for n in 1 2 3; do \"$SSH_ASKPASS\" \"question $n\" >\"$1/$n\"; echo $? >>\"$1/$n\"; done",
        );
        let first = asking.next();
        assert_eq!(
            (first.prompt, first.text.as_str()),
            (Prompt::Text, "question 1")
        );
        assert_eq!(first.from, asking.ssh.child.id());
        assert!(!first.is_gone());
        let vault = Vault::for_tests(true);
        let mut secret = vault.secret().unwrap();
        let longest = format!("{}x", "ü".repeat(secret::BYTES / 2));
        assert_eq!(longest.len(), secret::BYTES);
        assert!(secret.push(&longest));
        first.answer_secret(&secret).unwrap();
        asking.next().refuse();
        drop(asking.next());
        assert!(asking.read("1") == format!("{longest}\n0\n"));
        assert_eq!(asking.read("2"), "1\n");
        assert_eq!(asking.read("3"), "1\n");
    }

    /// Where users do not see the programs of others, a hidden helper is one
    /// that ede can not look at, and a helper that is not hidden must not have
    /// the answer.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_helper_hides_between_the_look_at_it_and_the_answer() {
        use std::os::unix::fs::MetadataExt;
        let me = getuid();
        if me.is_root() {
            // Everything belongs to `root`, hidden or not.
            return;
        }
        let fixture = Fixture::with("ssh");
        let (socket, listener) = fixture.ssh().0.folder.socket().unwrap();
        let mut helper = Command::new(fixture.helper())
            .arg("q")
            .env(SOCKET, socket.path())
            .env(TOKEN, "t")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let (ede, _) = listener.accept().unwrap();
        let (_, process) = peer(&ede).unwrap();
        let owner = || fs::metadata(format!("/proc/{process}/stat")).unwrap().uid();
        ede.set_read_timeout(Some(timeout())).unwrap();
        (&ede).read_exact(&mut [0; 4 + 1 + 1 + 1]).unwrap();
        thread::sleep(Duration::from_millis(50));
        assert_eq!(owner(), me.as_raw());
        pipe::send(&ede, &[KNOWN], LIMIT).unwrap();
        let until = deadline();
        while owner() == me.as_raw() {
            assert!(Instant::now() < until, "it does not hide");
            thread::sleep(Duration::from_millis(1));
        }
        pipe::send(&ede, &[0, 0, 0, 3, ANSWER, b'h', b'i'], LIMIT).unwrap();
        assert_eq!(helper.wait().unwrap().code(), Some(0));
        let mut answer = String::new();
        helper.stdout.unwrap().read_to_string(&mut answer).unwrap();
        assert_eq!(answer, "hi\n");
    }

    #[test]
    fn the_kind_of_question_comes_with_it() {
        let asking = Asking::start(
            "for SSH_ASKPASS_PROMPT in confirm none other; do\n\
             export SSH_ASKPASS_PROMPT; \"$SSH_ASKPASS\" q; done",
        );
        for prompt in [Prompt::Confirm, Prompt::Notice, Prompt::Text] {
            assert_eq!(asking.next().prompt, prompt);
        }
    }

    #[test]
    fn a_helper_that_ends_is_noticed() {
        let asking = Asking::start(
            "\"$SSH_ASKPASS\" q & echo $! >\"$1/part\"; mv \"$1/part\" \"$1/started\"; wait",
        );
        let asked = asking.next();
        assert!(!asked.is_gone());
        let file = asking.fixture.root().join("started");
        let until = deadline();
        while !file.exists() {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(1));
        }
        let helper = fs::read_to_string(file).unwrap();
        let helper = Pid::from_raw(helper.trim().parse().unwrap());
        nix::sys::signal::kill(helper, nix::sys::signal::Signal::SIGTERM).unwrap();
        while !asked.is_gone() {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn only_a_descendant_of_the_login_is_heard() {
        let mut asking = Asking::start(
            "sh -c '\"$SSH_ASKPASS\" below >\"$1/below\"; exit $?' sh \"$1\"; exec sleep 60",
        );
        let below = asking.next();
        assert_eq!(below.text, "below");
        assert_ne!(below.from, asking.ssh.child.id());
        below.answer("two down").unwrap();

        // Not started by the login's `ssh`, with the right token.
        let token = asking.ticket.token.clone();
        let output = asking.run(&token, "rt@h's password: ");
        assert_eq!((output.status.code(), output.stdout), (Some(1), vec![]));
        let output = asking.run(&random().unwrap(), "q");
        assert_eq!((output.status.code(), output.stdout), (Some(1), vec![]));
        assert!(asking.questions.try_recv().is_err());

        // The login is over, and then the socket is gone.
        asking.ssh.end(Duration::ZERO, || {});
        let socket = asking.socket();
        let Asking {
            desk,
            ticket,
            fixture,
            ..
        } = asking;
        drop(ticket);
        assert!(desk.state().logins.is_empty());
        desk.close();
        assert!(!socket.exists());
        let output = Command::new(fixture.helper())
            .arg("q")
            .env(SOCKET, socket)
            .env(TOKEN, token)
            .output()
            .unwrap();
        assert_eq!((output.status.code(), output.stdout), (Some(1), vec![]));
    }

    #[test]
    fn a_wrong_token_is_not_heard() {
        let mut asking = Asking::start(
            "EDE_SSH_ASK_TOKEN=00000000000000000000000000000000 \"$SSH_ASKPASS\" q >\"$1/a\"\n\
             echo $? >>\"$1/a\"\n\
             EDE_SSH_ASK_TOKEN=0 \"$SSH_ASKPASS\" q >\"$1/b\"; echo $? >>\"$1/b\"",
        );
        assert_eq!(asking.read("a"), "1\n");
        assert_eq!(asking.read("b"), "1\n");
        assert!(asking.questions.try_recv().is_err());
    }

    #[test]
    fn a_frame_has_a_limit() {
        // 16 KiB with the token and the kind.
        let mut asking = Asking::start(
            "long=$(printf '%*s' 16351 '')\n\
             \"$SSH_ASKPASS\" \"$long\" >\"$1/a\"; echo $? >>\"$1/a\"\n\
             \"$SSH_ASKPASS\" \"$long.\" >\"$1/b\"; echo $? >>\"$1/b\"",
        );
        let long = asking.next();
        assert_eq!(long.text.len(), 16351);
        long.answer("yes").unwrap();
        assert_eq!(asking.read("a"), "yes\n0\n");
        assert_eq!(asking.read("b"), "1\n");
        assert!(asking.questions.try_recv().is_err());
    }

    /// One that sends nothing, or not all of it, keeps nobody else waiting.
    #[test]
    fn a_silent_program_is_no_obstacle() {
        let asking = Asking::start("exit");
        let _silent = UnixStream::connect(asking.socket()).unwrap();
        let slow = UnixStream::connect(asking.socket()).unwrap();
        pipe::send(&slow, &[0, 0, 0, 40, b'0'], LIMIT).unwrap();
        let (to, questions) = channel();
        let (wake, _woken) = Wake::new().unwrap();
        let mut ssh = Command::new("sh");
        ssh.args(["-c", "\"$SSH_ASKPASS\" q; exit"]);
        let helper = asking.fixture.helper();
        let (_ssh, _ticket) = asking
            .desk
            .start(ssh, &helper, &asking.folder, to, wake)
            .unwrap();
        assert!(questions.recv_timeout(LIMIT / 2).is_ok());
    }

    /// Without the name of the socket, and without the thread that listens, nobody would
    /// hear the questions of the logins that come later.
    #[test]
    fn a_socket_that_was_lost_is_made_anew() {
        for ends in [false, true] {
            let asking = Asking::start("exit");
            let first = asking.socket();
            if ends {
                let is_over = || {
                    let state = asking.desk.state();
                    let socket = state.socket.as_ref().unwrap();
                    socket._open.shutdown(std::net::Shutdown::Both).unwrap();
                    socket.listens.is_finished()
                };
                let until = deadline();
                while !is_over() {
                    assert!(Instant::now() < until);
                }
            } else {
                fs::remove_file(&first).unwrap();
            }
            let (to, questions) = channel();
            let (wake, _woken) = Wake::new().unwrap();
            let mut ssh = Command::new("sh");
            ssh.args(["-c", "\"$SSH_ASKPASS\" q; exit"]);
            let helper = asking.fixture.helper();
            let (_ssh, _ticket) = asking
                .desk
                .start(ssh, &helper, &asking.folder, to, wake)
                .unwrap();
            assert_ne!(asking.socket(), first);
            assert!(questions.recv_timeout(timeout()).is_ok());
        }
    }

    #[test]
    fn questions_are_told_apart_by_their_text() {
        use Class::{NewServer, Other, Passphrase, Password};
        for (text, expected) in [
            ("(rt@web1) Password: ", Password),
            ("(rt@web1) Password:", Password),
            ("(rt@web1) Verification code: ", Other),
            ("(rt@web1) Enter passphrase for key '/x': ", Other),
            (
                "(rt@web1) The authenticity of host 'a' can't be established. (yes/no)? ",
                Other,
            ),
            ("(rt@web1) rt@web1's password: ", Other),
            ("(rt@web1) Please type 'yes' or 'no': ", Other),
            ("(rt web1) Password: ", Other),
            ("(rt web1) rt@web1's password: ", Other),
            ("(web1) Password: ", Other),
            (
                "The authenticity of host 'a (::1)' can't be established.\nyes? ",
                NewServer,
            ),
            ("Please type 'yes', 'no' or the fingerprint: ", NewServer),
            ("Please type 'yes' or 'no': ", NewServer),
            ("Please type 'yes' or 'no': no", Other),
            ("Enter passphrase for key '/x': ", Passphrase),
            ("rt@web1's password: ", Password),
            ("rt@web1's old password: ", Other),
            ("Enter password: ", Other),
            ("password: ", Other),
            ("", Other),
        ] {
            assert_eq!(class(Prompt::Text, text), expected, "{text}");
            assert_eq!(class(Prompt::Confirm, text), Class::Confirm);
            assert_eq!(class(Prompt::Notice, text), Class::Notice);
        }
    }
}
