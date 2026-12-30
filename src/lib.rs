//! Interactive paged text editor. Application state is independent of terminal ownership.
//!
//! See LICENSE.md for the GPLv3 section 7(b) attribution term for the Ede library.

mod app;
mod clipboard;
mod clock;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub use clipboard::macos_worker;
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub use clipboard::x11_worker;
#[doc(hidden)]
pub use ssh::ask::helper as ssh_helper;
#[doc(hidden)]
pub use syntax::serve as syntax_worker;
mod command;
pub mod document;
mod editor;
mod go_to;
mod ingress;
mod input;
mod picker;
mod recovery;
mod remote;
mod runtime;
pub mod search;
mod settings;
mod spool;
mod ssh;
pub mod status;
mod stream;
mod syntax;
mod terminal;
#[cfg(test)]
mod test_support;
mod text;
mod ui;
mod working_folder;

use ssh::address;
use std::{
    fmt, io,
    panic::{self, AssertUnwindSafe},
};
use std::{
    fs::File,
    io::IsTerminal,
    os::fd::AsFd,
    path::{Path, PathBuf},
};

use status::StatusInbox;
use terminal::{Signals, TerminalDriver, TerminalSession, UnixTerminal};

/// The soft descriptor limit asked for at startup, when the hard limit allows.
///
/// The few Tabs in use hold four files each, and Tabs at rest hold none, so a
/// window needs far less than this. It leaves room for snapshots, I/O and
/// workers when many Tabs have to stay awake at once.
///
/// All tests are one process. A window that a test has killed keeps its files open
/// there.
const DESCRIPTOR_TARGET: nix::libc::rlim_t = if cfg!(test) { 10_240 } else { 4096 };

/// Outcome of an interactive session, including externally requested termination.
pub struct Exit {
    /// Process exit status, zero for a normal quit or 128 plus the terminating signal.
    pub code: u8,
}

/// Runtime failure reported only after terminal restoration has been attempted.
#[derive(Debug)]
pub struct Failure {
    message: String,
    code: u8,
}

impl Failure {
    /// Exit status: 1 for ordinary errors, 101 for an unwinding panic.
    pub fn code(&self) -> u8 {
        self.code
    }
}

impl fmt::Display for Failure {
    /// Present the primary failure and any accompanying restoration failure.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

impl From<io::Error> for Failure {
    /// Startup/runtime I/O failures use the ordinary error exit status.
    fn from(error: io::Error) -> Self {
        Self {
            message: error.to_string(),
            code: 1,
        }
    }
}

/// Start an unnamed editor document after validating stdin, stdout, and TERM.
pub fn run() -> Result<Exit, Failure> {
    let (_sender, inbox) = status::mailbox();
    run_session(inbox, Vec::new(), None)
}

/// Start an unnamed editing session with a bounded background mailbox supplied by its caller.
///
/// This function owns the single terminal event reader for the duration of the session.
/// Only one interactive session may run in a process at a time. Callers must not print
/// diagnostics while it is active; the binary suppresses the default panic hook so
/// panic diagnostics are printed after restoration as well.
pub fn run_with_status(inbox: StatusInbox) -> Result<Exit, Failure> {
    run_session(inbox, Vec::new(), None)
}
/// Start a single-document editing session with an optional OS-native file path.
pub fn run_with_path(path: Option<PathBuf>) -> Result<Exit, Failure> {
    run_with_paths(path.into_iter().collect())
}
/// Start a session with OS-native paths in argument order.
pub fn run_with_paths(paths: Vec<PathBuf>) -> Result<Exit, Failure> {
    let (_sender, inbox) = status::mailbox();
    run_session(inbox, paths, None)
}

/// Start the ede CLI with an executable that implements the private syntax protocol.
#[doc(hidden)]
pub fn run_cli(paths: Vec<PathBuf>, executable: Option<PathBuf>) -> Result<Exit, Failure> {
    run_launch(paths, None, executable)
}

/// Validate CLI stream admission before terminal mode changes or recovery claims.
#[doc(hidden)]
pub fn run_launch(
    paths: Vec<PathBuf>,
    follow: Option<PathBuf>,
    executable: Option<PathBuf>,
) -> Result<Exit, Failure> {
    run_launch_with_config(paths, follow, executable, false)
}

/// Run the CLI, optionally disabling user configuration for this run.
#[doc(hidden)]
pub fn run_launch_with_config(
    paths: Vec<PathBuf>,
    follow: Option<PathBuf>,
    executable: Option<PathBuf>,
    safe: bool,
) -> Result<Exit, Failure> {
    use nix::sys::stat::{SFlag, fstat};
    let stdin = io::stdin();
    let terminal_input = stdin.is_terminal();
    if follow.is_some() && (!terminal_input || !paths.is_empty()) {
        return Err(Failure {
            message: "--follow requires terminal stdin and exactly one file".into(),
            code: 2,
        });
    }
    let startup = split_startup(&paths, follow.as_deref(), terminal_input)?;
    let folder = startup_folder(&paths, follow.as_deref(), terminal_input)?;
    terminal::validate_output()?;
    let (terminal, source) = if terminal_input {
        // One on a server is among the files of that server.
        let follow = follow.filter(|_| startup.on_server.is_none());
        (UnixTerminal::default(), follow.map(stream::Source::Follow))
    } else {
        let kind = SFlag::from_bits_truncate(fstat(&stdin).map_err(io::Error::from)?.st_mode)
            & SFlag::S_IFMT;
        if !matches!(kind, SFlag::S_IFIFO | SFlag::S_IFREG) {
            return Err(Failure::from(io::Error::other(
                "interactive mode requires terminal, pipe, or regular-file stdin",
            )));
        }
        let terminal = UnixTerminal::controlling().map_err(|error| {
            io::Error::other(format!(
                "piped input requires a foreground controlling terminal: {error}"
            ))
        })?;
        let inherited = File::from(stdin.as_fd().try_clone_to_owned()?);
        // Replacing fd 0 removes the extra pipe reader before spawning any helper.
        nix::unistd::dup2_stdin(
            terminal
                .input()?
                .ok_or_else(|| io::Error::other("missing controlling terminal"))?,
        )
        .map_err(io::Error::from)?;
        (terminal, Some(stream::Source::Stdin(inherited)))
    };
    provide_descriptor_headroom();
    let (_sender, inbox) = status::mailbox();
    let startup = match folder {
        Some(folder) => stream::Startup {
            source,
            folder: Some(folder),
            ..stream::Startup::default()
        },
        None => stream::Startup { source, ..startup },
    };
    run_validated(inbox, startup, executable, terminal, safe)
}

/// Recognize `ede DIR` before the terminal is acquired.
///
/// A directory must be the only path, without `--follow` or piped stdin; any
/// other combination, including `--follow DIR`, is a usage error (exit
/// status 2) so no session is created. The folder must also be listable. Returns the folder's root as it
/// will be stored: absolute, with `.` and `..` resolved but symlinks kept.
fn startup_folder(
    paths: &[PathBuf],
    follow: Option<&Path>,
    terminal_input: bool,
) -> Result<Option<PathBuf>, Failure> {
    let usage = |message: &str| Failure {
        message: message.into(),
        code: 2,
    };
    let is_folder = |path: &Path| {
        !is_url_argument(path.as_os_str())
            && !address::is_address(path.as_os_str())
            && std::fs::metadata(path).is_ok_and(|m| m.is_dir())
    };
    let folder_usage = || usage(FOLDER_AND_INPUT);
    if follow.is_some_and(is_folder) {
        return Err(folder_usage());
    }
    let folders = paths.iter().filter(|path| is_folder(path)).count();
    if folders == 0 {
        return Ok(None);
    }
    if folders > 1 {
        return Err(usage(ONE_FOLDER));
    }
    if paths.len() > 1 {
        return Err(usage(FOLDER_AND_FILES));
    }
    if follow.is_some() || !terminal_input {
        return Err(folder_usage());
    }
    let root = recovery::catalog::folder::normalize_root(&paths[0], &std::env::current_dir()?);
    recovery::catalog::folder::check_root(&root).map_err(|reason| {
        Failure::from(io::Error::other(format!("{}: {reason}", root.display())))
    })?;
    Ok(Some(root))
}

/// Whether a command-line argument names a remote URL rather than a local path.
///
/// Arguments starting with `http://` or `https://` (ASCII case-insensitive)
/// are URLs; anything else, including `./http://…`, is a local path.
fn is_url_argument(argument: &std::ffi::OsStr) -> bool {
    let bytes = argument.as_encoded_bytes();
    [b"http://".as_slice(), b"https://".as_slice()]
        .iter()
        .any(|prefix| {
            bytes.len() >= prefix.len() && bytes[..prefix.len()].eq_ignore_ascii_case(prefix)
        })
}

/// Separate HTTP(S) addresses, files of a server and files of this computer,
/// each in the order in which they came. The files have to be on one computer.
///
/// A folder of a server has to be the only argument, without piped input. An
/// address that says that it is one, as it has no path or ends with `/`, is
/// refused here. For the others the server has to be asked.
fn split_startup(
    arguments: &[PathBuf],
    follow: Option<&Path>,
    terminal_input: bool,
) -> Result<stream::Startup, Failure> {
    let refuse = |message: String| Failure { message, code: 2 };
    let mut startup = stream::Startup::default();
    let followed = follow.filter(|path| address::is_address(path.as_os_str()));
    let follows = followed.is_some();
    for argument in followed
        .into_iter()
        .chain(arguments.iter().map(|path| &**path))
    {
        if is_url_argument(argument.as_os_str()) {
            startup.urls.push(argument.to_string_lossy().into_owned());
            continue;
        }
        if !address::is_address(argument.as_os_str()) {
            startup.paths.push(argument.to_owned());
            continue;
        }
        let mut address = address::parse(argument.as_os_str()).map_err(refuse)?;
        let path = address.path.take();
        let path = path.unwrap_or_else(|| stream::HOME.into());
        match &mut startup.on_server {
            None => {
                startup.on_server = Some(stream::OnServer {
                    address,
                    paths: vec![path],
                    no_folder: None,
                    follows,
                });
            }
            Some(on_server) if on_server.address == address => on_server.paths.push(path),
            Some(on_server) => {
                return Err(refuse(format!(
                    "files on {} and on {address} cannot be opened together; start ede once for each",
                    on_server.address
                )));
            }
        }
    }
    if let Some(on_server) = startup
        .on_server
        .as_ref()
        .filter(|_| !startup.paths.is_empty())
    {
        return Err(refuse(format!(
            "files on this computer and on {} cannot be opened together; start ede once for each",
            on_server.address
        )));
    }
    if let Some(on_server) = &mut startup.on_server {
        let folders = on_server.paths.iter().filter(|path| is_folder_path(path));
        let folders = folders.count();
        on_server.no_folder = if folders > 1 {
            Some(ONE_FOLDER)
        } else if arguments.len() > 1 {
            Some(FOLDER_AND_FILES)
        } else if follows || !terminal_input {
            Some(FOLDER_AND_INPUT)
        } else {
            None
        };
        if let Some(reason) = on_server.no_folder.filter(|_| folders > 0) {
            return Err(refuse(reason.into()));
        }
    }
    Ok(startup)
}

const ONE_FOLDER: &str = "open one folder at a time";
const FOLDER_AND_FILES: &str = "a folder cannot be opened together with files";
const FOLDER_AND_INPUT: &str = "a folder cannot be opened with piped input or --follow";

/// Whether the path of a server is meant to be a folder, whatever is there.
fn is_folder_path(path: &Path) -> bool {
    path.as_os_str().as_encoded_bytes().ends_with(b"/") || path == Path::new(stream::HOME)
}

/// Raise the process's soft limit toward [`DESCRIPTOR_TARGET`], when permitted,
/// before opening document stores. Under a lower hard limit, a tab that gets
/// no descriptors reports the failure and the others keep working.
fn provide_descriptor_headroom() {
    use nix::sys::resource::{Resource::RLIMIT_NOFILE, getrlimit, setrlimit};

    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        if let Ok((soft, hard)) = getrlimit(RLIMIT_NOFILE) {
            let target = hard.min(DESCRIPTOR_TARGET);
            if soft < target {
                let _ = setrlimit(RLIMIT_NOFILE, target, hard);
            }
        }
    });
}

/// Shared lifecycle boundary for embedded callers and command-line document startup.
fn run_session(
    inbox: StatusInbox,
    paths: Vec<PathBuf>,
    executable: Option<PathBuf>,
) -> Result<Exit, Failure> {
    terminal::validate()?;
    run_validated(
        inbox,
        stream::Startup {
            paths,
            ..stream::Startup::default()
        },
        executable,
        UnixTerminal::default(),
        false,
    )
}

fn run_validated(
    inbox: StatusInbox,
    startup: stream::Startup,
    executable: Option<PathBuf>,
    terminal: UnixTerminal,
    safe: bool,
) -> Result<Exit, Failure> {
    let launch_directory = std::env::current_dir()?;
    let recovery = recovery::Options::environment()?;
    let desktop_clipboard = if safe {
        None
    } else {
        clipboard::discover(executable.as_deref())
    };
    // Keep signal subscriptions alive through explicit restoration and the Drop retry.
    let signals = Signals::register()?;
    let mut session = TerminalSession::new(terminal);
    let result = guarded(&mut session, |session| {
        session.acquire()?;
        runtime::run(
            session,
            &signals,
            inbox,
            runtime::Launch {
                directory: launch_directory,
                documents: startup,
                recovery,
                syntax_program: executable,
                desktop_clipboard,
                config: settings::Location::discover(safe),
            },
        )
    });
    if session.output_lost() {
        // The client's parser may still be inside the abandoned control string.
        return Ok(result.unwrap_or(Exit { code: 1 }));
    }
    result
}

/// Catch unwinding while the owner remains alive, then combine primary and cleanup outcomes.
fn guarded<D: TerminalDriver>(
    session: &mut TerminalSession<D>,
    operation: impl FnOnce(&mut TerminalSession<D>) -> io::Result<Exit>,
) -> Result<Exit, Failure> {
    let result = panic::catch_unwind(AssertUnwindSafe(|| operation(session)));
    let cleanup = session.restore();
    let result = match result {
        Ok(result) => result.map_err(Failure::from),
        Err(payload) => {
            let text = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unknown panic");
            Err(Failure {
                message: format!("application panicked: {text}"),
                code: 101,
            })
        }
    };
    match (result, cleanup) {
        (Ok(exit), Ok(())) => Ok(exit),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(error)) => Err(Failure {
            message: format!("terminal restoration failed: {error}"),
            code: 1,
        }),
        (Err(mut failure), Err(error)) => {
            failure
                .message
                .push_str(&format!("; terminal restoration also failed: {error}"));
            Err(failure)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::Mode;

    /// URL arguments are detected by scheme; `./` keeps a URL-like name local.
    #[test]
    fn startup_separates_url_arguments_from_paths() {
        let arguments = [
            "a.txt",
            "HTTPS://example.com/x.rs",
            "./http://not-a-url",
            "http://h/",
            "ftp://f",
        ];
        let startup = split_startup(&arguments.map(PathBuf::from), None, true).unwrap();
        assert_eq!(
            startup.paths,
            ["a.txt", "./http://not-a-url", "ftp://f"].map(PathBuf::from)
        );
        assert_eq!(startup.urls, ["HTTPS://example.com/x.rs", "http://h/"]);
    }

    /// C4: the files that are named together are on one computer, and an address
    /// that is wrong is refused before anything starts.
    #[test]
    fn startup_takes_the_files_of_one_server() {
        let split = |arguments: &[&str]| {
            let arguments: Vec<_> = arguments.iter().map(PathBuf::from).collect();
            split_startup(&arguments, None, true)
        };
        let startup = split(&["ssh://rt@web1/a", "https://h/", "SSH://rt@web1/b c"]).unwrap();
        let on_server = startup.on_server.unwrap();
        assert_eq!(on_server.address.to_string(), "rt@web1");
        assert_eq!(on_server.paths, ["/a", "/b c"].map(PathBuf::from));
        assert_eq!(on_server.no_folder, Some(FOLDER_AND_FILES));
        assert_eq!(startup.urls, ["https://h/"]);
        let together = "cannot be opened together; start ede once for each";
        for (arguments, expected) in [
            (
                &["a.txt", "ssh://web1/a"][..],
                format!("files on this computer and on web1 {together}"),
            ),
            (
                &["ssh://web1/a", "ssh://db1:2222/a"],
                format!("files on web1 and on db1:2222 {together}"),
            ),
            (
                &["ssh://web1/a", "ssh://rt@web1/a"],
                format!("files on web1 and on rt@web1 {together}"),
            ),
            (
                &["ssh://web1:0/a"],
                "Not an ssh:// address: the port must be 1 to 65535".into(),
            ),
            (
                &["ssh://web1", "ssh://web1/a"],
                "a folder cannot be opened together with files".into(),
            ),
            (
                &["https://h/", "ssh://web1/srv/"],
                "a folder cannot be opened together with files".into(),
            ),
            (
                &["ssh://web1/a/", "ssh://web1", "ssh://web1/b"],
                "open one folder at a time".into(),
            ),
        ] {
            let refused = split(arguments).err().unwrap();
            assert_eq!((refused.message, refused.code), (expected, 2));
        }
        // C1: a folder is the only argument, and nothing is piped in.
        for (argument, path) in [
            ("ssh://web1", "."),
            ("ssh://web1/", "/"),
            ("ssh://web1/srv/", "/srv/"),
            ("ssh://web1/srv", "/srv"),
        ] {
            let on_server = split(&[argument]).unwrap().on_server.unwrap();
            assert_eq!(on_server.paths, [PathBuf::from(path)]);
            assert_eq!(on_server.no_folder, None);
            let piped = split_startup(&[argument.into()], None, false);
            let expected = "a folder cannot be opened with piped input or --follow";
            match piped {
                // It can be a file.
                Ok(startup) => {
                    assert_eq!(argument, "ssh://web1/srv");
                    assert_eq!(startup.on_server.unwrap().no_folder, Some(expected));
                }
                Err(refused) => {
                    assert_eq!((&*refused.message, refused.code), (expected, 2));
                }
            }
        }
        // Following takes one file, which only the server can tell from a folder.
        let follow = |address: &str| split_startup(&[], Some(Path::new(address)), true);
        let on_server = follow("ssh://web1/log").unwrap().on_server.unwrap();
        assert_eq!(on_server.paths, [PathBuf::from("/log")]);
        assert_eq!(on_server.no_folder, Some(FOLDER_AND_INPUT));
        assert!(on_server.follows);
        assert!(
            !split(&["ssh://web1/log"])
                .unwrap()
                .on_server
                .unwrap()
                .follows
        );
        for folder in ["ssh://web1", "ssh://web1/log/"] {
            let refused = follow(folder).err().unwrap();
            assert_eq!((&*refused.message, refused.code), (FOLDER_AND_INPUT, 2));
        }
        assert!(follow("app.log").unwrap().on_server.is_none());
    }

    /// Force restoration failures to verify diagnostics preserve the primary cause and exit code.
    struct FailingCleanup;

    impl TerminalDriver for FailingCleanup {
        /// Setup succeeds; cleanup always fails to exercise compound failures.
        fn set(&mut self, _mode: Mode, enabled: bool) -> io::Result<()> {
            if enabled {
                Ok(())
            } else {
                Err(io::Error::other("cleanup failed"))
            }
        }
    }

    /// Primary I/O failures and panics survive a second error during terminal restoration.
    #[test]
    fn primary_failure_and_panic_are_preserved() {
        for panic in [false, true] {
            let mut session = TerminalSession::new(FailingCleanup);
            let error = guarded(&mut session, |session| {
                session.acquire()?;
                if panic {
                    panic!("primary panic");
                }
                Err(io::Error::other("primary read failure"))
            })
            .err()
            .unwrap();
            assert_eq!(error.code(), if panic { 101 } else { 1 });
            assert!(error.to_string().contains(if panic {
                "primary panic"
            } else {
                "primary read failure"
            }));
            assert!(error.to_string().contains("restoration also failed"));
        }
    }
}
