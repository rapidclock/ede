//! A real `sshd` for tests, on this computer and with keys of its own.
//!
//! No daemon runs. A thread of the test listens, and starts an `sshd` for each
//! connection, so that no port can be taken by another program and nothing is
//! left behind.

use super::deadline;
use nix::{
    sys::signal::{Signal, killpg},
    unistd::{Pid, User, getuid},
};
use std::{
    fs::{self, File},
    net::{SocketAddr, TcpListener},
    os::{fd::OwnedFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const SSHD: &str = "/usr/sbin/sshd";

const THERE: u8 = 0;
/// Nothing answers any more, as when a cable was pulled.
const FROZEN: u8 = 1;
/// Everything is refused.
const GONE: u8 = 2;

/// How often the thread that listens looks around.
const LOOK: Duration = Duration::from_millis(5);

/// A server that knows one key.
pub struct Server {
    folder: tempfile::TempDir,
    address: SocketAddr,
    shared: Arc<Shared>,
    listens: Option<JoinHandle<()>>,
}

/// What a test and the thread that listens tell each other.
#[derive(Default)]
struct Shared {
    is_over: AtomicBool,
    /// How many connections there are.
    open: AtomicUsize,
    /// Cut them.
    cuts: AtomicBool,
    /// How the server is to be: one of [`THERE`], [`FROZEN`] and [`GONE`].
    is: AtomicU8,
    /// How it is.
    was: AtomicU8,
}

/// The name of the user who runs the test, as whom every login is.
pub fn user() -> String {
    User::from_uid(getuid()).unwrap().unwrap().name
}

impl Server {
    /// A server that offers file transfer and commands.
    pub fn plain() -> Option<Self> {
        Self::start("Subsystem sftp internal-sftp\n")
    }

    /// A server with these lines in its configuration. `None`, and a line that
    /// says so, where there is no `sshd`. The checks on GitHub have one and
    /// must not skip.
    pub fn start(options: &str) -> Option<Self> {
        if !Path::new(SSHD).exists() {
            assert!(std::env::var_os("CI").is_none(), "{SSHD} is missing");
            eprintln!("Skipped: {SSHD} is missing");
            return None;
        }
        let folder = tempfile::Builder::new().prefix("eds").tempdir().unwrap();
        let path = folder.path().to_owned();
        for name in ["host", "key"] {
            make_key(&path.join(name), "");
        }
        fs::copy(path.join("key.pub"), path.join("accepted")).unwrap();
        let text = format!(
            "HostKey {folder}/host\nAuthorizedKeysFile {folder}/accepted\nStrictModes no\n\
             UsePAM no\nPidFile none\nPermitRootLogin yes\nLogLevel VERBOSE\n{options}",
            folder = path.display(),
        );
        fs::write(path.join("config"), text).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let shared = Arc::<Shared>::default();
        let told = shared.clone();
        let listens = thread::spawn(move || listen(&listener, &path, &told));
        Some(Self {
            folder,
            address,
            shared,
            listens: Some(listens),
        })
    }

    pub fn port(&self) -> u16 {
        self.address.port()
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    /// The file with the key that this server accepts.
    pub fn key(&self) -> String {
        self.path("key").display().to_string()
    }

    /// How the server is named in a list of known servers.
    pub fn host(&self) -> String {
        format!("[127.0.0.1]:{}", self.port())
    }

    /// Put the server's present key into `file`, under this name.
    pub fn make_known(&self, file: &Path, name: &str) {
        let key = fs::read_to_string(self.path("host.pub")).unwrap();
        fs::write(file, format!("{name} {key}")).unwrap();
    }

    /// Give the server another key.
    pub fn replace_host_key(&self) {
        for name in ["host", "host.pub"] {
            fs::remove_file(self.path(name)).unwrap();
        }
        make_key(&self.path("host"), "");
    }

    /// What `sshd` wrote about all connections.
    pub fn log(&self) -> String {
        fs::read_to_string(self.path("log")).unwrap_or_default()
    }

    /// How often somebody logged in.
    pub fn logins(&self) -> usize {
        self.log().matches("Accepted publickey").count()
    }

    /// Cut all connections, as when the server goes down.
    pub fn stop_connections(&self) {
        self.shared.cuts.store(true, Ordering::Release);
    }

    /// Answer nothing from now on, on no connection, as when the network is
    /// gone.
    pub fn freeze(&self) {
        self.shared.is.store(FROZEN, Ordering::Release);
        let until = deadline();
        while self.shared.was.load(Ordering::Acquire) != FROZEN {
            assert!(Instant::now() < until, "The server does not freeze");
            thread::sleep(LOOK);
        }
    }

    /// Cut all connections, and refuse new ones.
    pub fn go(&self) {
        self.shared.is.store(GONE, Ordering::Release);
        self.stop_connections();
    }

    /// Be there again, also for the connections that waited.
    pub fn come_back(&self) {
        self.shared.is.store(THERE, Ordering::Release);
    }

    /// How many connections there are now.
    pub fn connections(&self) -> usize {
        self.shared.open.load(Ordering::Acquire)
    }

    /// Wait until every connection has ended.
    pub fn wait_until_idle(&self) {
        let until = deadline();
        while self.connections() > 0 {
            assert!(Instant::now() < until, "{}", self.log());
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.is_over.store(true, Ordering::Release);
        if let Some(listens) = self.listens.take() {
            let _ = listens.join();
        }
    }
}

/// Make a shell script that can be run.
pub fn make_program(file: &Path, text: &str) {
    // Another process writes it: a file that this one has open for writing can
    // not be run, and any test's new process would hold it open.
    let written = Command::new("sh")
        .args(["-c", "printf %s \"$2\" > \"$1\" && chmod 700 \"$1\"", "sh"])
        .arg(file)
        .arg(text)
        .status()
        .unwrap();
    assert!(written.success());
}

/// Make a key without the program's questions.
pub fn make_key(file: &Path, passphrase: &str) {
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", passphrase, "-C", "test", "-f"])
        .arg(file)
        .stdin(Stdio::null())
        .status()
        .unwrap();
    assert!(made.success());
}

fn listen(listener: &TcpListener, folder: &Path, shared: &Shared) {
    let mut was = THERE;
    let log = File::options()
        .create(true)
        .append(true)
        .open(folder.join("log"))
        .unwrap();
    let mut children: Vec<Child> = Vec::new();
    while !shared.is_over.load(Ordering::Acquire) {
        let now = shared.is.load(Ordering::Acquire);
        // Before anything goes on, so that a frozen connection says nothing more.
        if shared.cuts.swap(false, Ordering::AcqRel) || now == GONE {
            children
                .iter()
                .for_each(|child| send(child, Signal::SIGKILL));
        }
        children.retain_mut(|child| child.try_wait().unwrap().is_none());
        shared.open.store(children.len(), Ordering::Release);
        if now != was {
            let stops = now == FROZEN;
            let signal = if stops {
                Signal::SIGSTOP
            } else {
                Signal::SIGCONT
            };
            children.iter().for_each(|child| send(child, signal));
            was = now;
            shared.was.store(now, Ordering::Release);
        }
        // Who comes to a frozen server waits in the queue of the socket.
        let next = (now != FROZEN).then(|| listener.accept().ok()).flatten();
        let Some((socket, _)) = next else {
            thread::sleep(LOOK);
            continue;
        };
        if now == GONE {
            continue;
        }
        socket.set_nonblocking(false).unwrap();
        let input = OwnedFd::from(socket);
        let output = input.try_clone().unwrap();
        let child = Command::new(SSHD)
            .args(["-i", "-e", "-f"])
            .arg(folder.join("config"))
            .stdin(input)
            .stdout(output)
            .stderr(log.try_clone().unwrap())
            .process_group(0)
            .spawn()
            .unwrap();
        children.push(child);
    }
    for mut child in children {
        send(&child, Signal::SIGKILL);
        let _ = child.wait();
    }
}

/// Send this to an `sshd` that was not waited for yet, and to the second process
/// that it has after a login. That one would keep the connection.
fn send(child: &Child, signal: Signal) {
    let _ = killpg(Pid::from_raw(child.id().cast_signed()), signal);
}
