//! A real `sshd` for tests, on this computer and with keys of its own.
//!
//! No daemon runs. A thread of the test listens, and starts an `sshd` for each
//! connection, so that no port can be taken by another program and nothing is
//! left behind.

use super::options::{Config, Target};
use crate::test_support::deadline;
use nix::unistd::{User, getuid};
use std::{
    fs::{self, File},
    net::{SocketAddr, TcpListener},
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const SSHD: &str = "/usr/sbin/sshd";

/// A server that knows one key.
pub(crate) struct Server {
    folder: tempfile::TempDir,
    address: SocketAddr,
    is_over: Arc<AtomicBool>,
    /// How many connections there are.
    open: Arc<AtomicUsize>,
    /// Cut them.
    cuts: Arc<AtomicBool>,
    listens: Option<JoinHandle<()>>,
}

/// The name of the user who runs the test, as whom every login is.
pub(crate) fn user() -> String {
    User::from_uid(getuid()).unwrap().unwrap().name
}

impl Server {
    /// A server that offers file transfer and commands.
    pub(crate) fn plain() -> Option<Self> {
        Self::start("Subsystem sftp internal-sftp\n")
    }

    /// A server with these lines in its configuration. `None`, and a line that
    /// says so, where there is no `sshd`. The checks on GitHub have one and
    /// must not skip.
    pub(crate) fn start(options: &str) -> Option<Self> {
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
        let is_over = Arc::new(AtomicBool::new(false));
        let open = Arc::new(AtomicUsize::new(0));
        let cuts = Arc::new(AtomicBool::new(false));
        let shared = (is_over.clone(), open.clone(), cuts.clone());
        let listens = thread::spawn(move || {
            listen(&listener, &path, &shared.0, &shared.1, &shared.2);
        });
        Some(Self {
            folder,
            address,
            is_over,
            open,
            cuts,
            listens: Some(listens),
        })
    }

    pub(crate) fn port(&self) -> u16 {
        self.address.port()
    }

    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    /// The file with the key that this server accepts.
    pub(crate) fn key(&self) -> String {
        self.path("key").display().to_string()
    }

    /// How the server is named in a list of known servers.
    pub(crate) fn host(&self) -> String {
        format!("[127.0.0.1]:{}", self.port())
    }

    /// Put the server's present key into `file`, under this name.
    pub(crate) fn make_known(&self, file: &Path, name: &str) {
        let key = fs::read_to_string(self.path("host.pub")).unwrap();
        fs::write(file, format!("{name} {key}")).unwrap();
    }

    /// Give the server another key.
    pub(crate) fn replace_host_key(&self) {
        for name in ["host", "host.pub"] {
            fs::remove_file(self.path(name)).unwrap();
        }
        make_key(&self.path("host"), "");
    }

    /// A target for this server that uses the accepted key and keeps the
    /// server's keys in `known`.
    pub(crate) fn target(&self, name: &str, known: &Path) -> Target {
        let mut target = Target {
            name: name.into(),
            host: Some("127.0.0.1".into()),
            port: Some(self.port()),
            ..Target::default()
        };
        for (key, value) in [
            ("IdentityFile", self.key().as_str()),
            ("IdentitiesOnly", "yes"),
            ("IdentityAgent", "none"),
            ("UserKnownHostsFile", &known.display().to_string()),
        ] {
            target
                .options
                .add(key, value, super::options::Scope::Target)
                .unwrap();
        }
        target
    }

    /// What `sshd` wrote about all connections.
    pub(crate) fn log(&self) -> String {
        fs::read_to_string(self.path("log")).unwrap_or_default()
    }

    /// How often somebody logged in.
    pub(crate) fn logins(&self) -> usize {
        self.log().matches("Accepted publickey").count()
    }

    /// Cut all connections, as when the server goes down.
    pub(crate) fn stop_connections(&self) {
        self.cuts.store(true, Ordering::Release);
    }

    /// Wait until every connection has ended.
    pub(crate) fn wait_until_idle(&self) {
        let until = deadline();
        while self.open.load(Ordering::Acquire) > 0 {
            assert!(Instant::now() < until, "{}", self.log());
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.is_over.store(true, Ordering::Release);
        if let Some(listens) = self.listens.take() {
            let _ = listens.join();
        }
    }
}

/// Make a key without the program's questions.
pub(crate) fn make_key(file: &Path, passphrase: &str) {
    let made = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", passphrase, "-C", "test", "-f"])
        .arg(file)
        .stdin(Stdio::null())
        .status()
        .unwrap();
    assert!(made.success());
}

/// The settings with these targets.
pub(crate) fn config(targets: impl Into<Vec<Target>>) -> Config {
    Config {
        targets: targets.into(),
        drop_after: 45,
        ..Config::default()
    }
}

fn listen(
    listener: &TcpListener,
    folder: &Path,
    is_over: &AtomicBool,
    open: &AtomicUsize,
    cuts: &AtomicBool,
) {
    let log = File::options()
        .create(true)
        .append(true)
        .open(folder.join("log"))
        .unwrap();
    let mut children: Vec<Child> = Vec::new();
    while !is_over.load(Ordering::Acquire) {
        if cuts.swap(false, Ordering::AcqRel) {
            for child in &mut children {
                let _ = child.kill();
            }
        }
        children.retain_mut(|child| child.try_wait().unwrap().is_none());
        open.store(children.len(), Ordering::Release);
        let Ok((socket, _)) = listener.accept() else {
            thread::sleep(Duration::from_millis(5));
            continue;
        };
        socket.set_nonblocking(false).unwrap();
        let input = OwnedFd::from(socket);
        let output = input.try_clone().unwrap();
        let child = Command::new(SSHD)
            .args(["-i", "-e", "-f"])
            .arg(folder.join("config"))
            .stdin(input)
            .stdout(output)
            .stderr(log.try_clone().unwrap())
            .spawn()
            .unwrap();
        children.push(child);
    }
    for mut child in children {
        let _ = child.kill();
        let _ = child.wait();
    }
}
