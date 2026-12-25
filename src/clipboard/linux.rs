//! Associate a local Ubuntu GUI session with the PTY and its Xorg or Xwayland endpoint.
use super::transport_process;
use nix::{libc, unistd::Uid};
use std::{
    ffi::{CStr, CString, OsString, c_char, c_void},
    fs,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{ffi::OsStringExt, fs::MetadataExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Endpoint {
    executable: PathBuf,
    session: String,
    display: OsString,
    authority: Option<OsString>,
    peer: i32,
    terminal: u32,
}

const TERMINALS: &[&str] = &[
    "/usr/libexec/gnome-terminal-server",
    "/usr/lib/gnome-terminal/gnome-terminal-server",
    "/usr/libexec/ptyxis-agent",
    "/usr/bin/kgx",
    "/usr/bin/ptyxis",
    "/usr/bin/xterm",
];

fn stat(pid: u32) -> Option<(u32, i32)> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace().skip(1);
    let parent = fields.next()?.parse().ok()?;
    let tty = fields.nth(2)?.parse().ok()?;
    Some((parent, tty))
}

fn owns_master(pid: u32, tty: i32) -> bool {
    let index = libc::minor(tty as libc::dev_t);
    let pty_manager = Path::new("/dev/pts/ptmx");
    fs::read_dir(format!("/proc/{pid}/fdinfo")).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let descriptor = entry.file_name();
            if !fs::read_link(Path::new(&format!("/proc/{pid}/fd")).join(&descriptor))
                .is_ok_and(|target| target == pty_manager || target == Path::new("/dev/ptmx"))
            {
                return false;
            }
            fs::read_to_string(entry.path()).is_ok_and(|info| {
                info.lines().any(|line| {
                    line.strip_prefix("tty-index:")
                        .is_some_and(|value| value.trim().parse::<u32>() == Ok(index))
                })
            })
        })
    })
}

/// The program that process `pid` runs, when the process is one of `uid`.
fn program(pid: u32, uid: u32) -> Option<PathBuf> {
    let process = PathBuf::from(format!("/proc/{pid}"));
    let is_own = fs::metadata(&process).ok()?.uid() == uid;
    is_own.then(|| fs::read_link(process.join("exe")).ok())?
}

fn terminal_process(uid: u32) -> Option<u32> {
    let (mut pid, tty) = stat(std::process::id())?;
    if tty == 0 || !(136..=143).contains(&libc::major(tty as libc::dev_t)) {
        return None;
    }
    for _ in 0..32 {
        if pid <= 1 {
            return None;
        }
        let executable = program(pid, uid)?;
        if transport_process(&executable) {
            return None;
        }
        if TERMINALS.iter().any(|path| executable == Path::new(path)) && owns_master(pid, tty) {
            return Some(pid);
        }
        pid = stat(pid)?.0;
    }
    None
}

fn process_environment(pid: u32) -> Option<Vec<(OsString, OsString)>> {
    let env = fs::read(format!("/proc/{pid}/environ")).ok()?;
    Some(
        env.split(|byte| *byte == 0)
            .filter_map(|entry| {
                let end = entry.iter().position(|byte| *byte == b'=')?;
                Some((
                    OsString::from_vec(entry[..end].to_vec()),
                    OsString::from_vec(entry[end + 1..].to_vec()),
                ))
            })
            .collect(),
    )
}

fn peer(path: &std::ffi::OsStr) -> Option<(i32, u32)> {
    let bytes = path.as_encoded_bytes();
    // SAFETY: Linux Unix-domain addresses and peer credentials are plain C records.
    unsafe {
        let mut address: libc::sockaddr_un = std::mem::zeroed();
        if bytes.len() >= address.sun_path.len() || bytes.contains(&0) {
            return None;
        }
        address.sun_family = libc::AF_UNIX as _;
        for (target, &byte) in address.sun_path.iter_mut().zip(bytes) {
            *target = byte as c_char;
        }
        let length = std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1;
        let fd = libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        );
        if fd < 0 {
            return None;
        }
        let fd = OwnedFd::from_raw_fd(fd);
        if libc::connect(fd.as_raw_fd(), (&raw const address).cast(), length as _) != 0 {
            return None;
        }
        socket_peer(fd.as_raw_fd())
    }
}

/// Read the credentials of the actual connection before sending clipboard data.
pub(super) fn socket_peer(fd: RawFd) -> Option<(i32, u32)> {
    // SAFETY: getsockopt writes one ucred to an appropriately sized record.
    unsafe {
        let mut credentials: libc::ucred = std::mem::zeroed();
        let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let result = libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &raw mut size,
        );
        (result == 0 && size as usize == std::mem::size_of::<libc::ucred>())
            .then_some((credentials.pid, credentials.uid))
    }
}

fn gnome_shell(facts: &impl Facts, pid: i32, session: &str) -> bool {
    if facts.executable(pid).as_deref() != Some(Path::new("/usr/bin/gnome-shell")) {
        return false;
    }
    if let Some(owner) = facts.pid_session(pid as u32) {
        return owner == session;
    }
    // GNOME normally runs its compositor in a systemd user service outside
    // the logind scope. A nested GNOME Shell launched from the terminal does not.
    facts
        .cgroup(pid)
        .is_some_and(|groups| compositor_service(&groups))
}

fn compositor_service(groups: &str) -> bool {
    groups.lines().any(|group| {
        group.ends_with("/session.slice/org.gnome.Shell@wayland.service")
            || group.ends_with("/session.slice/org.gnome.Shell@ubuntu.service")
    })
}

fn x_display(display: &std::ffi::OsStr) -> Option<(&str, &str)> {
    let display = display.to_str()?;
    let number = display
        .strip_prefix(':')?
        .strip_suffix(".0")
        .unwrap_or_else(|| &display[1..]);
    (!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
        .then_some((display, number))
}

/// Everything [`Endpoint::local`] asks of the machine.
///
/// [`System`] reads the live process tree, `/proc`, logind and the display
/// sockets. Tests supply fixed facts instead, so each refusal of [`decide`]
/// can be checked without a desktop session.
trait Facts {
    /// The real user id of this process.
    fn uid(&self) -> u32;
    /// The terminal emulator that owns this process's PTY, if it is one ede trusts.
    fn terminal(&self, uid: u32) -> Option<u32>;
    /// The environment of process `pid`.
    fn environment(&self, pid: u32) -> Option<Vec<(OsString, OsString)>>;
    /// This process's own value of `key`.
    fn own_env(&self, key: &str) -> Option<OsString>;
    /// Whether the logind library could be loaded.
    fn logind(&self) -> bool;
    /// The graphical session of user `uid`.
    fn uid_display(&self, uid: u32) -> Option<String>;
    /// The logind session of process `pid`.
    fn pid_session(&self, pid: u32) -> Option<String>;
    /// A boolean `sd_session_is_*` property of `session`.
    fn flag(&self, name: &CStr, session: &str) -> Option<bool>;
    /// A string `sd_session_get_*` property of `session`.
    fn property(&self, name: &CStr, session: &str) -> Option<String>;
    /// The (pid, uid) at the other end of the Unix socket at `path`.
    fn peer(&self, path: &std::ffi::OsStr) -> Option<(i32, u32)>;
    /// The executable of process `pid`.
    fn executable(&self, pid: i32) -> Option<PathBuf>;
    /// The parent of process `pid`.
    fn parent(&self, pid: u32) -> Option<u32>;
    /// The owner, whether it is a directory, and the mode of `path`, without
    /// following a link.
    fn directory(&self, path: &Path) -> Option<(u32, bool, u32)>;
    /// The cgroup listing of process `pid`.
    fn cgroup(&self, pid: i32) -> Option<String>;
}

/// The live machine. logind is loaded on first use.
#[derive(Default)]
struct System {
    login: std::cell::OnceCell<Option<Login>>,
}

impl System {
    fn login(&self) -> Option<&Login> {
        self.login.get_or_init(Login::open).as_ref()
    }
}

impl Facts for System {
    fn uid(&self) -> u32 {
        Uid::current().as_raw()
    }

    fn terminal(&self, uid: u32) -> Option<u32> {
        terminal_process(uid)
    }

    fn environment(&self, pid: u32) -> Option<Vec<(OsString, OsString)>> {
        process_environment(pid)
    }

    fn own_env(&self, key: &str) -> Option<OsString> {
        std::env::var_os(key)
    }

    fn logind(&self) -> bool {
        self.login().is_some()
    }

    fn uid_display(&self, uid: u32) -> Option<String> {
        self.login()?.uid_display(uid)
    }

    fn pid_session(&self, pid: u32) -> Option<String> {
        self.login()?.pid_session(pid)
    }

    fn flag(&self, name: &CStr, session: &str) -> Option<bool> {
        self.login()?.flag(name, session)
    }

    fn property(&self, name: &CStr, session: &str) -> Option<String> {
        self.login()?.property(name, session)
    }

    fn peer(&self, path: &std::ffi::OsStr) -> Option<(i32, u32)> {
        peer(path)
    }

    fn executable(&self, pid: i32) -> Option<PathBuf> {
        fs::read_link(format!("/proc/{pid}/exe")).ok()
    }

    fn parent(&self, pid: u32) -> Option<u32> {
        stat(pid).map(|(parent, _)| parent)
    }

    fn directory(&self, path: &Path) -> Option<(u32, bool, u32)> {
        fs::symlink_metadata(path)
            .ok()
            .map(|metadata| (metadata.uid(), metadata.is_dir(), metadata.mode()))
    }

    fn cgroup(&self, pid: i32) -> Option<String> {
        fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()
    }
}

/// `key` from the terminal's environment, only when this process has the
/// same value: environment-backed paths must come from the identified desktop.
fn same_env(facts: &impl Facts, settings: &[(OsString, OsString)], key: &str) -> Option<OsString> {
    let trusted = settings.iter().find(|(name, _)| name == key)?.1.clone();
    (facts.own_env(key).as_ref() == Some(&trusted)).then_some(trusted)
}

/// Prove that this process runs in a terminal of the active, local, seat0
/// graphical session of its own user, and find that session's Xorg or
/// Xwayland endpoint. Any doubt is a refusal (`None`).
fn decide(facts: &impl Facts, executable: &Path) -> Option<Endpoint> {
    let uid = facts.uid();
    let terminal = facts.terminal(uid)?;
    let terminal_env = facts.environment(terminal)?;
    if !facts.logind() {
        return None;
    }
    let session = facts.uid_display(uid)?;
    if facts
        .pid_session(terminal)
        .is_some_and(|owner| owner != session)
        || !facts.flag(c"sd_session_is_active", &session)?
        || facts.flag(c"sd_session_is_remote", &session)?
        || facts.property(c"sd_session_get_seat", &session)? != "seat0"
    {
        return None;
    }
    let display = same_env(facts, &terminal_env, "DISPLAY")?;
    let (_, number) = x_display(&display)?;
    let authority = same_env(facts, &terminal_env, "XAUTHORITY");
    if facts.own_env("XAUTHORITY") != authority
        || authority
            .as_ref()
            .is_some_and(|path| !Path::new(path).is_absolute())
    {
        return None;
    }
    let authority = authority.or_else(|| {
        let home = PathBuf::from(same_env(facts, &terminal_env, "HOME")?);
        home.is_absolute()
            .then(|| home.join(".Xauthority").into_os_string())
    });
    let (peer_pid, peer_uid) = facts.peer(format!("/tmp/.X11-unix/X{number}").as_ref())?;
    match facts.property(c"sd_session_get_type", &session)?.as_str() {
        "x11" => {
            let declared = facts.property(c"sd_session_get_display", &session)?;
            if x_display(declared.as_ref())?.1 != number
                || !matches!(peer_uid, 0) && peer_uid != uid
                || !facts.executable(peer_pid).is_some_and(|path| {
                    ["/usr/lib/xorg/Xorg", "/usr/bin/Xorg"]
                        .iter()
                        .any(|server| path == Path::new(server))
                })
            {
                return None;
            }
        }
        "wayland" if peer_uid == uid => {
            let runtime = same_env(facts, &terminal_env, "XDG_RUNTIME_DIR")?;
            let wayland = same_env(facts, &terminal_env, "WAYLAND_DISPLAY")?;
            let runtime_path = Path::new(&runtime);
            let socket_name = wayland.to_str()?;
            if runtime_path != Path::new(&format!("/run/user/{uid}"))
                || !socket_name.strip_prefix("wayland-").is_some_and(|number| {
                    !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
                })
                || !facts
                    .directory(runtime_path)
                    .is_some_and(|(owner, directory, mode)| {
                        owner == uid && directory && mode & 0o077 == 0
                    })
            {
                return None;
            }
            let (compositor, compositor_uid) =
                facts.peer(runtime_path.join(wayland).as_os_str())?;
            let same_server = peer_pid == compositor
                || (facts.executable(peer_pid).as_deref() == Some(Path::new("/usr/bin/Xwayland"))
                    && facts.parent(peer_pid as u32) == Some(compositor as u32));
            if compositor_uid != uid || !same_server || !gnome_shell(facts, compositor, &session) {
                return None;
            }
        }
        _ => return None,
    }
    // Keep the exact local display and credentials proved above. No inherited
    // toolkit, Wayland socket, or forwarded-display variables reach the helper.
    Some(Endpoint {
        executable: executable.to_owned(),
        session,
        display,
        authority,
        peer: peer_pid,
        terminal,
    })
}

impl Endpoint {
    pub(super) fn local(executable: &Path) -> Option<Self> {
        decide(&System::default(), executable)
    }

    pub(super) fn valid(&self) -> bool {
        Self::local(&self.executable).as_ref() == Some(self)
    }

    pub(super) fn command(&self, write: bool) -> Command {
        use std::os::unix::process::CommandExt;
        let mut command = Command::new(&self.executable);
        command
            .process_group(0)
            .env_clear()
            .env("DISPLAY", &self.display)
            .env("EDE_X11_PEER", self.peer.to_string())
            .stderr(Stdio::null())
            .arg(if write {
                "--ede-x11-clipboard-write"
            } else {
                "--ede-x11-clipboard-read"
            });
        if let Some(authority) = &self.authority {
            command.env("XAUTHORITY", authority);
        }
        command
    }
}

/// Bind the stable logind APIs without imposing a systemd linker dependency on other Linux systems.
struct Login(*mut c_void);

impl Login {
    fn open() -> Option<Self> {
        // SAFETY: fixed library name. The handle owns these symbols until Drop.
        let library = unsafe {
            libc::dlopen(
                c"libsystemd.so.0".as_ptr(),
                libc::RTLD_NOW | libc::RTLD_LOCAL,
            )
        };
        (!library.is_null()).then_some(Self(library))
    }

    fn transport_string(&self, call: impl FnOnce(*mut *mut c_char) -> i32) -> Option<String> {
        let mut result = std::ptr::null_mut();
        if call(&mut result) < 0 || result.is_null() {
            return None;
        }
        // SAFETY: sd-login returns a malloc-owned NUL-terminated result on success.
        unsafe {
            let text = CStr::from_ptr(result).to_str().ok().map(str::to_owned);
            libc::free(result.cast());
            text
        }
    }

    fn uid_display(&self, uid: u32) -> Option<String> {
        // SAFETY: this symbol has the sd_uid_get_display ABI.
        unsafe {
            let symbol = libc::dlsym(self.0, c"sd_uid_get_display".as_ptr());
            if symbol.is_null() {
                return None;
            }
            let function: unsafe extern "C" fn(libc::uid_t, *mut *mut c_char) -> i32 =
                std::mem::transmute(symbol);
            self.transport_string(|value| function(uid, value))
        }
    }

    fn pid_session(&self, pid: u32) -> Option<String> {
        // SAFETY: this symbol has the sd_pid_get_session ABI.
        unsafe {
            let symbol = libc::dlsym(self.0, c"sd_pid_get_session".as_ptr());
            if symbol.is_null() {
                return None;
            }
            let function: unsafe extern "C" fn(libc::pid_t, *mut *mut c_char) -> i32 =
                std::mem::transmute(symbol);
            self.transport_string(|value| function(pid as libc::pid_t, value))
        }
    }

    fn property(&self, name: &CStr, session: &str) -> Option<String> {
        let session = CString::new(session).ok()?;
        // SAFETY: callers supply only sd_session_get_* string property symbols.
        unsafe {
            let symbol = libc::dlsym(self.0, name.as_ptr());
            if symbol.is_null() {
                return None;
            }
            let function: unsafe extern "C" fn(*const c_char, *mut *mut c_char) -> i32 =
                std::mem::transmute(symbol);
            self.transport_string(|value| function(session.as_ptr(), value))
        }
    }

    fn flag(&self, name: &CStr, session: &str) -> Option<bool> {
        let session = CString::new(session).ok()?;
        // SAFETY: callers supply only sd_session_is_* boolean property symbols.
        unsafe {
            let symbol = libc::dlsym(self.0, name.as_ptr());
            if symbol.is_null() {
                return None;
            }
            let function: unsafe extern "C" fn(*const c_char) -> i32 = std::mem::transmute(symbol);
            match function(session.as_ptr()) {
                value if value < 0 => None,
                value => Some(value != 0),
            }
        }
    }
}

impl Drop for Login {
    fn drop(&mut self) {
        // SAFETY: no symbol may outlive this handle.
        unsafe { libc::dlclose(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Ubuntu names the desktop session's GNOME Shell instance after its session.
    #[test]
    fn ubuntu_session_compositor_is_distinct_from_nested_shells() {
        let scope = "0::/user.slice/user-1000.slice/user@1000.service";
        assert!(compositor_service(&format!(
            "{scope}/session.slice/org.gnome.Shell@ubuntu.service"
        )));
        assert!(compositor_service(&format!(
            "{scope}/session.slice/org.gnome.Shell@wayland.service"
        )));
        assert!(!compositor_service(&format!(
            "{scope}/app.slice/org.gnome.Shell@ubuntu.service"
        )));
        assert!(!compositor_service(&format!(
            "{scope}/session.slice/nested-shell.scope"
        )));
    }

    /// Told to a test process that it is to be the ede of
    /// [`the_clipboard_is_found_from_a_protected_ede`].
    const PROTECTED: &str = "EDE_TEST_PROTECTED";

    /// Check C14 of logging in: ede looks at itself first when it looks for its
    /// terminal. After it has kept a password, the system shows the files of
    /// its process in `/proc` to nobody else.
    #[test]
    fn the_clipboard_is_found_from_a_protected_ede() {
        if std::env::var_os(PROTECTED).is_none() {
            // A process of its own, since protection is for a whole process.
            let status = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("clipboard::linux::tests::the_clipboard_is_found_from_a_protected_ede")
                .env(PROTECTED, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        crate::ssh::secret::hide();
        assert!(!nix::sys::prctl::get_dumpable().unwrap());
        let (ede, uid) = (std::process::id(), Uid::current().as_raw());
        assert_eq!(program(ede, uid), std::env::current_exe().ok());
        assert_eq!(program(ede, uid + 1), None);
        assert_eq!(stat(ede).unwrap().0, std::os::unix::process::parent_id());
    }

    use std::collections::HashMap;

    /// Fixed answers for [`decide`], built as a valid session and then broken
    /// one fact at a time.
    #[derive(Clone, Default)]
    struct Fake {
        uid: u32,
        terminal: Option<u32>,
        terminal_env: Option<Vec<(OsString, OsString)>>,
        own_env: HashMap<String, OsString>,
        logind: bool,
        uid_display: Option<String>,
        sessions: HashMap<u32, String>,
        flags: HashMap<String, bool>,
        properties: HashMap<String, String>,
        peers: HashMap<OsString, (i32, u32)>,
        executables: HashMap<i32, PathBuf>,
        parents: HashMap<u32, u32>,
        directories: HashMap<PathBuf, (u32, bool, u32)>,
        cgroups: HashMap<i32, String>,
    }

    impl Facts for Fake {
        fn uid(&self) -> u32 {
            self.uid
        }
        fn terminal(&self, uid: u32) -> Option<u32> {
            assert_eq!(uid, self.uid);
            self.terminal
        }
        fn environment(&self, pid: u32) -> Option<Vec<(OsString, OsString)>> {
            (Some(pid) == self.terminal).then(|| self.terminal_env.clone())?
        }
        fn own_env(&self, key: &str) -> Option<OsString> {
            self.own_env.get(key).cloned()
        }
        fn logind(&self) -> bool {
            self.logind
        }
        fn uid_display(&self, uid: u32) -> Option<String> {
            assert_eq!(uid, self.uid);
            self.uid_display.clone()
        }
        fn pid_session(&self, pid: u32) -> Option<String> {
            self.sessions.get(&pid).cloned()
        }
        fn flag(&self, name: &CStr, session: &str) -> Option<bool> {
            assert_eq!(Some(session), self.uid_display.as_deref());
            self.flags.get(name.to_str().unwrap()).copied()
        }
        fn property(&self, name: &CStr, session: &str) -> Option<String> {
            assert_eq!(Some(session), self.uid_display.as_deref());
            self.properties.get(name.to_str().unwrap()).cloned()
        }
        fn peer(&self, path: &std::ffi::OsStr) -> Option<(i32, u32)> {
            self.peers.get(path).copied()
        }
        fn executable(&self, pid: i32) -> Option<PathBuf> {
            self.executables.get(&pid).cloned()
        }
        fn parent(&self, pid: u32) -> Option<u32> {
            self.parents.get(&pid).copied()
        }
        fn directory(&self, path: &Path) -> Option<(u32, bool, u32)> {
            self.directories.get(path).copied()
        }
        fn cgroup(&self, pid: i32) -> Option<String> {
            self.cgroups.get(&pid).cloned()
        }
    }

    const ME: u32 = 1000;
    const TERMINAL: u32 = 4242;

    impl Fake {
        fn both_env(&mut self, key: &str, value: &str) {
            self.terminal_env
                .get_or_insert_with(Vec::new)
                .push((key.into(), value.into()));
            self.own_env.insert(key.into(), value.into());
        }
        fn flag_value(&mut self, name: &str, value: bool) {
            self.flags.insert(name.into(), value);
        }
        fn property_value(&mut self, name: &str, value: &str) {
            self.properties.insert(name.into(), value.into());
        }

        /// A terminal in the active local seat0 Xorg session of user 1000.
        fn x11() -> Self {
            let mut facts = Self {
                uid: ME,
                terminal: Some(TERMINAL),
                logind: true,
                uid_display: Some("c1".into()),
                ..Self::default()
            };
            facts.both_env("DISPLAY", ":0");
            facts.both_env("HOME", "/home/u");
            facts.sessions.insert(TERMINAL, "c1".into());
            facts.flag_value("sd_session_is_active", true);
            facts.flag_value("sd_session_is_remote", false);
            facts.property_value("sd_session_get_seat", "seat0");
            facts.property_value("sd_session_get_type", "x11");
            facts.property_value("sd_session_get_display", ":0");
            facts.peers.insert("/tmp/.X11-unix/X0".into(), (700, 0));
            facts.executables.insert(700, "/usr/lib/xorg/Xorg".into());
            facts
        }

        /// A terminal in GNOME's Wayland session, reaching Xwayland.
        fn wayland() -> Self {
            let mut facts = Self::x11();
            facts.property_value("sd_session_get_type", "wayland");
            facts.both_env("XDG_RUNTIME_DIR", "/run/user/1000");
            facts.both_env("WAYLAND_DISPLAY", "wayland-0");
            facts.peers.insert("/tmp/.X11-unix/X0".into(), (800, ME));
            facts.executables.insert(800, "/usr/bin/Xwayland".into());
            facts.parents.insert(800, 900);
            facts
                .peers
                .insert("/run/user/1000/wayland-0".into(), (900, ME));
            facts.executables.insert(900, "/usr/bin/gnome-shell".into());
            facts.cgroups.insert(
                900,
                "0::/user.slice/user-1000.slice/user@1000.service/session.slice/\
                 org.gnome.Shell@ubuntu.service"
                    .into(),
            );
            facts
                .directories
                .insert("/run/user/1000".into(), (ME, true, 0o40700));
            facts
        }

        fn decide(&self) -> Option<Endpoint> {
            decide(self, Path::new("/usr/bin/ede"))
        }
    }

    fn endpoint(display: &str, authority: Option<&str>, peer: i32) -> Endpoint {
        Endpoint {
            executable: "/usr/bin/ede".into(),
            session: "c1".into(),
            display: display.into(),
            authority: authority.map(Into::into),
            peer,
            terminal: TERMINAL,
        }
    }

    /// A proved local session gives the exact display, authority file and
    /// server: Xorg (root or the user's own), and Xwayland or a compositor
    /// serving X itself under Wayland.
    #[test]
    fn local_sessions_are_accepted_with_their_proven_endpoint() {
        let x11 = Fake::x11();
        assert_eq!(
            x11.decide(),
            Some(endpoint(":0", Some("/home/u/.Xauthority"), 700))
        );
        let mut variant = x11.clone();
        variant.peers.insert("/tmp/.X11-unix/X0".into(), (700, ME));
        variant.executables.insert(700, "/usr/bin/Xorg".into());
        assert!(variant.decide().is_some(), "the user's own Xorg");
        let mut variant = x11.clone();
        variant.both_env("XAUTHORITY", "/run/user/1000/gdm/Xauthority");
        assert_eq!(
            variant.decide(),
            Some(endpoint(":0", Some("/run/user/1000/gdm/Xauthority"), 700))
        );
        let mut variant = x11.clone();
        variant.sessions.clear();
        assert!(
            variant.decide().is_some(),
            "a terminal outside any logind scope"
        );
        let mut variant = Fake::x11();
        variant.terminal_env = Some(vec![("DISPLAY".into(), ":0.0".into())]);
        variant.own_env.insert("DISPLAY".into(), ":0.0".into());
        assert_eq!(
            variant.decide(),
            Some(endpoint(":0.0", None, 700)),
            "no HOME: no authority file is guessed"
        );
        let mut variant = Fake::x11();
        variant.both_env("HOME", "relative");
        variant.terminal_env = Some(vec![
            ("DISPLAY".into(), ":0".into()),
            ("HOME".into(), "relative".into()),
        ]);
        assert_eq!(variant.decide(), Some(endpoint(":0", None, 700)));

        let wayland = Fake::wayland();
        assert_eq!(
            wayland.decide(),
            Some(endpoint(":0", Some("/home/u/.Xauthority"), 800))
        );
        let mut variant = wayland.clone();
        variant.peers.insert("/tmp/.X11-unix/X0".into(), (900, ME));
        assert_eq!(
            variant.decide(),
            Some(endpoint(":0", Some("/home/u/.Xauthority"), 900)),
            "the compositor serves X itself"
        );
        let mut variant = wayland.clone();
        variant.sessions.insert(900, "c1".into());
        variant.cgroups.clear();
        assert!(
            variant.decide().is_some(),
            "a compositor in the same logind session"
        );
    }

    /// Every fact that is missing, remote, foreign or nested refuses the
    /// native route.
    #[test]
    fn each_doubtful_fact_refuses_the_native_route() {
        type Break = fn(&mut Fake);
        let x11: &[(&str, Break)] = &[
            ("no trusted terminal (an ssh or tmux ancestor)", |f| {
                f.terminal = None
            }),
            ("terminal environment unreadable", |f| f.terminal_env = None),
            ("no logind", |f| f.logind = false),
            ("no graphical session", |f| f.uid_display = None),
            ("terminal in another session", |f| {
                f.sessions.insert(TERMINAL, "c2".into());
            }),
            ("session inactive", |f| {
                f.flag_value("sd_session_is_active", false)
            }),
            ("activity unknown", |f| {
                f.flags.remove("sd_session_is_active");
            }),
            ("session remote", |f| {
                f.flag_value("sd_session_is_remote", true)
            }),
            ("remoteness unknown", |f| {
                f.flags.remove("sd_session_is_remote");
            }),
            ("another seat", |f| {
                f.property_value("sd_session_get_seat", "seat1")
            }),
            ("no seat", |f| {
                f.properties.remove("sd_session_get_seat");
            }),
            ("DISPLAY differs from the terminal's", |f| {
                f.own_env.insert("DISPLAY".into(), ":1".into());
            }),
            ("DISPLAY unset here", |f| {
                f.own_env.remove("DISPLAY");
            }),
            ("forwarded DISPLAY", |f| {
                f.terminal_env = Some(vec![("DISPLAY".into(), "localhost:10.0".into())]);
                f.own_env.insert("DISPLAY".into(), "localhost:10.0".into());
            }),
            ("another screen", |f| {
                f.terminal_env = Some(vec![("DISPLAY".into(), ":0.1".into())]);
                f.own_env.insert("DISPLAY".into(), ":0.1".into());
            }),
            ("XAUTHORITY set only here", |f| {
                f.own_env.insert("XAUTHORITY".into(), "/tmp/x".into());
            }),
            ("relative XAUTHORITY", |f| f.both_env("XAUTHORITY", "x")),
            ("no X socket peer", |f| f.peers.clear()),
            ("declared display differs", |f| {
                f.property_value("sd_session_get_display", ":1")
            }),
            ("no declared display", |f| {
                f.properties.remove("sd_session_get_display");
            }),
            ("X server of another user", |f| {
                f.peers.insert("/tmp/.X11-unix/X0".into(), (700, 1001));
            }),
            ("not Xorg", |f| {
                f.executables.insert(700, "/usr/bin/Xvfb".into());
            }),
            ("X server executable unreadable", |f| f.executables.clear()),
            ("a tty session", |f| {
                f.property_value("sd_session_get_type", "tty")
            }),
            ("no session type", |f| {
                f.properties.remove("sd_session_get_type");
            }),
        ];
        for (name, broken) in x11 {
            let mut facts = Fake::x11();
            broken(&mut facts);
            assert_eq!(facts.decide(), None, "x11: {name}");
        }
        let wayland: &[(&str, Break)] = &[
            ("X socket served by root", |f| {
                f.peers.insert("/tmp/.X11-unix/X0".into(), (800, 0));
            }),
            ("runtime directory of another path", |f| {
                f.both_env("XDG_RUNTIME_DIR", "/tmp/run")
            }),
            ("XDG_RUNTIME_DIR differs here", |f| {
                f.own_env
                    .insert("XDG_RUNTIME_DIR".into(), "/run/user/1001".into());
            }),
            ("no WAYLAND_DISPLAY", |f| {
                f.terminal_env
                    .as_mut()
                    .unwrap()
                    .retain(|(key, _)| key != "WAYLAND_DISPLAY");
            }),
            ("WAYLAND_DISPLAY without a number", |f| {
                f.both_env("WAYLAND_DISPLAY", "wayland-")
            }),
            ("WAYLAND_DISPLAY not numbered", |f| {
                f.both_env("WAYLAND_DISPLAY", "wayland-x")
            }),
            ("WAYLAND_DISPLAY another name", |f| {
                f.both_env("WAYLAND_DISPLAY", "weston-0")
            }),
            ("runtime directory open to its group", |f| {
                f.directories
                    .insert("/run/user/1000".into(), (ME, true, 0o40750));
            }),
            ("runtime directory open to others", |f| {
                f.directories
                    .insert("/run/user/1000".into(), (ME, true, 0o40701));
            }),
            ("runtime directory of another user", |f| {
                f.directories
                    .insert("/run/user/1000".into(), (1001, true, 0o40700));
            }),
            ("runtime path not a directory", |f| {
                f.directories
                    .insert("/run/user/1000".into(), (ME, false, 0o120777));
            }),
            ("runtime directory missing", |f| f.directories.clear()),
            ("no compositor socket peer", |f| {
                f.peers
                    .remove(std::ffi::OsStr::new("/run/user/1000/wayland-0"));
            }),
            ("compositor of another user", |f| {
                f.peers
                    .insert("/run/user/1000/wayland-0".into(), (900, 1001));
            }),
            ("Xwayland not started by the compositor", |f| {
                f.parents.insert(800, 1);
            }),
            ("X server neither Xwayland nor the compositor", |f| {
                f.executables.insert(800, "/usr/bin/Xorg".into());
            }),
            ("compositor not GNOME Shell", |f| {
                f.executables.insert(900, "/usr/bin/weston".into());
            }),
            ("compositor in another logind session", |f| {
                f.sessions.insert(900, "c2".into());
            }),
            ("a nested GNOME Shell", |f| {
                f.cgroups
                    .insert(900, "0::/user.slice/user-1000.slice/session-2.scope".into());
            }),
        ];
        for (name, broken) in wayland {
            let mut facts = Fake::wayland();
            broken(&mut facts);
            assert_eq!(facts.decide(), None, "wayland: {name}");
        }
    }

    /// Only a local display on screen 0 is accepted.
    #[test]
    fn display_names_are_local_and_numbered() {
        let parse = |name: &str| x_display(name.as_ref()).map(|(_, number)| number.to_owned());
        assert_eq!(parse(":0").as_deref(), Some("0"));
        assert_eq!(parse(":12").as_deref(), Some("12"));
        assert_eq!(parse(":12.0").as_deref(), Some("12"));
        for refused in [
            "",
            ":",
            ":.0",
            ":0.1",
            ":0.",
            "localhost:0",
            "unix:0",
            "0",
            ":a",
            ":0x",
            " :0",
        ] {
            assert_eq!(parse(refused), None, "{refused:?}");
        }
        use std::os::unix::ffi::OsStrExt;
        assert_eq!(x_display(std::ffi::OsStr::from_bytes(b":\xff")), None);
    }

    /// `/proc` readers see this process: its parent, its environment entries
    /// split at the first `=`, and nothing for a missing process.
    #[test]
    fn proc_readers_see_this_process() {
        let me = std::process::id();
        let (parent, _) = stat(me).expect("own stat");
        assert_eq!(parent, std::os::unix::process::parent_id());
        let environment = process_environment(me).expect("own environment");
        let path = std::env::var_os("PATH").expect("PATH is set for tests");
        assert!(
            environment
                .iter()
                .any(|(key, value)| key == "PATH" && *value == path)
        );
        let child = std::process::Command::new("sh")
            .args(["-c", "exec cat"])
            .env_clear()
            .env("EDE_PROBE", "a=b=c")
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut child = scopeguard(child);
        let deadline = crate::test_support::deadline();
        let environment = loop {
            let environment = process_environment(child.id()).unwrap();
            if environment.iter().any(|(key, _)| key == "EDE_PROBE") {
                break environment;
            }
            assert!(std::time::Instant::now() < deadline, "the probe never ran");
            std::thread::sleep(std::time::Duration::from_millis(2));
        };
        assert!(environment.contains(&("EDE_PROBE".into(), "a=b=c".into())));
        assert_eq!(stat(child.id()).unwrap().0, me);
        drop(child.stdin.take());
        let gone = child.id();
        child.wait().unwrap();
        assert_eq!(stat(gone), None);
        assert_eq!(process_environment(gone), None);
    }

    /// Kills and reaps the child when the test ends, however it ends.
    struct Reaped(std::process::Child);

    impl std::ops::Deref for Reaped {
        type Target = std::process::Child;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl std::ops::DerefMut for Reaped {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.0
        }
    }

    impl Drop for Reaped {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn scopeguard(child: std::process::Child) -> Reaped {
        Reaped(child)
    }

    /// A socket's peer credentials name the listening process; a missing
    /// path, a path too long for a socket address and one with NUL give
    /// nothing.
    #[test]
    fn socket_peers_are_read_from_the_connection() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("s");
        let _listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        assert_eq!(
            peer(path.as_os_str()),
            Some((std::process::id() as i32, Uid::current().as_raw()))
        );
        assert_eq!(peer(root.path().join("missing").as_os_str()), None);
        let long = format!("/{}", "x".repeat(200));
        assert_eq!(peer(long.as_ref()), None);
        use std::os::unix::ffi::OsStrExt;
        assert_eq!(peer(std::ffi::OsStr::from_bytes(b"/tmp/a\0b")), None);
        let file = root.path().join("file");
        fs::write(&file, "").unwrap();
        assert_eq!(peer(file.as_os_str()), None, "not a socket");
    }

    /// The process holding a PTY's master owns that terminal; another PTY's
    /// index, or a process without the master, does not.
    #[test]
    fn the_master_holder_owns_its_terminal() {
        use std::os::unix::fs::MetadataExt as _;
        let first = nix::pty::openpty(None, None).unwrap();
        let second = nix::pty::openpty(None, None).unwrap();
        let rdev = |fd: &OwnedFd| {
            fs::metadata(format!("/proc/self/fd/{}", fd.as_raw_fd()))
                .unwrap()
                .rdev()
        };
        let tty = rdev(&first.slave) as i32;
        let other = rdev(&second.slave) as i32;
        assert_ne!(tty, other);
        let me = std::process::id();
        assert!(owns_master(me, tty));
        assert!(owns_master(me, other));
        drop(second);
        assert!(!owns_master(me, other), "the master is closed");
        assert!(owns_master(me, tty));
        let parent = std::os::unix::process::parent_id();
        assert!(!owns_master(parent, tty) || parent == me);
        assert!(!owns_master(u32::MAX, tty), "no such process");
    }
}
