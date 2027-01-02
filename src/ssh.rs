//! ede's use of the system's `ssh`: targets, options, and what `ssh` makes of
//! them.
//!
//! ede has no ssh implementation of its own. It runs the `ssh` on `PATH`,
//! which brings the user's keys, agent and configuration with it. What this
//! module adds is the configuration file that ede hands to `ssh`, so that the
//! options stored in ede and those of the user's ssh config apply in the
//! agreed order (see [`options`]):
//!
//! 1. the target's own options in ede;
//! 2. the user's ssh config, `~/.ssh/config` with its includes;
//! 3. the system's ssh config, `/etc/ssh/ssh_config`;
//! 4. ede's Global options and the general drop time.
//!
//! The parts:
//!
//! - [`address`]: how the user names a server and a file on it.
//! - [`options`]: targets and options, the rules for them, and the text of the
//!   generated file. Reads and writes nothing.
//! - [`hosts`]: the names of the hosts in the user's ssh config.
//! - [`folder`]: the private folder with a short, plain path that the
//!   generated files are in.
//! - [`probe`]: runs `ssh -V` and `ssh -G` with a time limit, and finds the
//!   option that a message of `ssh` is about.
//! - [`connect`]: logs in to a server, and keeps the connection.
//! - [`connections`]: the one connection to each server that everything in this
//!   Instance shares, and what became of it when it dropped.
//! - [`schedule`]: when ede tries again after that.
//! - [`sleep`]: notices that the computer was asleep.
//! - [`outcome`]: why a login did not succeed, by the messages of `ssh`.
//! - [`ask`]: the questions of `ssh`, and ede as the program that `ssh` starts
//!   to ask them.
//! - [`secret`]: the locked memory for what the user types, and what ede
//!   remembers of it until it closes.
//! - [`command`]: runs a command on the server over a connection.
//! - [`find`]: picks the files that can hold a text, with the server's own
//!   programs.
//! - [`files`]: reads, writes and lists files of the server over a connection.
//! - [`sftp`]: the packets of that.
//! - [`loss`]: what a file would lose if a new one took its place.
//! - [`pipe`] and [`process`]: pipes that never make a thread wait too long,
//!   and an `ssh` that runs for longer.
//!
//! [`Ssh`] ties them together. Its calls wait for a program or a file and
//! belong on a thread of their own, except where they say otherwise. No type
//! here depends on the interface.
//!
//! ede never writes to the user's ssh config. The only place in this module
//! that writes is [`folder`], in ede's own folder.

pub(crate) mod address;
pub(crate) mod ask;
pub(crate) mod command;
pub(crate) mod connect;
pub(crate) mod connections;
pub(crate) mod files;
pub(crate) mod find;
pub(crate) mod folder;
pub(crate) mod hosts;
pub(crate) mod loss;
pub(crate) mod options;
pub(crate) mod outcome;
mod pipe;
pub(crate) mod probe;
mod process;
pub(crate) mod schedule;
pub(crate) mod secret;
mod sftp;
mod sleep;
#[cfg(test)]
pub(crate) mod test_server;

use connect::Destination;
use folder::Folder;
use hosts::Host;
use nix::unistd::{User, getuid};
use options::{Config, Origin, Part, Place};
use probe::{Ended, Found, LIMIT, Refusal};
use secret::Vault;
use std::{
    collections::HashMap,
    ffi::OsString,
    fmt, io,
    path::PathBuf,
    process::Command,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// How many targets are checked at the same time before a save.
const CHECKS: usize = 4;

/// How many targets without an answer a message names.
const NAMED: usize = 3;

/// The host name that Global options are checked with when no target is
/// changed. The top-level domain `invalid` never exists.
const NO_HOST: &str = "ede-check.invalid";

/// How long a login can go on without progress, while no question is open.
const PATIENCE: Duration = Duration::from_secs(120);

/// How long a server can leave a request for files without any answer.
const SILENCE: Duration = Duration::from_secs(60);

/// How long a server can take for a sign of life after the computer was asleep.
/// `ssh` itself would wait longer for a connection that did not survive that.
const REVIVAL: Duration = Duration::from_secs(10);

/// Which program is `ssh`, and where its configuration files are.
#[derive(Clone, Debug)]
pub(crate) struct Sources {
    /// The program, looked up on `PATH` when it holds no `/`.
    pub program: OsString,
    /// The user's ssh config. A user without an account record has none.
    pub user: Option<PathBuf>,
    /// The system's ssh config.
    pub system: PathBuf,
    /// The home folder that `~` and relative paths in an `Include` line are
    /// under. `ssh` takes it from `HOME`, unlike the place of the config.
    pub home: PathBuf,
    /// How long a login can go on without progress.
    pub patience: Duration,
    /// How long a server can leave a request for files without any answer.
    pub silence: Duration,
    /// How long a server can take for a sign of life after a sleep.
    pub revival: Duration,
    /// Read the messages of `ssh` only when a question has arrived, to force
    /// the order in which that could go wrong.
    #[cfg(test)]
    pub reads_late: bool,
}

impl Sources {
    /// The sources of the user who runs ede.
    fn of_user() -> Self {
        let account = User::from_uid(getuid()).ok().flatten();
        Self::of(account.map(|user| user.dir), std::env::var_os("HOME"))
    }

    /// The sources for a user with the home folder `account` in the account
    /// record, where `ssh` too looks for the config, and `home` in `HOME`.
    fn of(account: Option<PathBuf>, home: Option<OsString>) -> Self {
        // `ssh` would take a relative one from the folder ede runs in.
        let account = account.filter(|home| home.is_absolute());
        let home = home
            .map(PathBuf::from)
            .filter(|home| !home.as_os_str().is_empty())
            .or_else(|| account.clone())
            .unwrap_or_default();
        Self {
            program: "ssh".into(),
            user: account.map(|home| home.join(".ssh/config")),
            system: "/etc/ssh/ssh_config".into(),
            home,
            patience: PATIENCE,
            silence: SILENCE,
            revival: REVIVAL,
            #[cfg(test)]
            reads_late: false,
        }
    }
}

/// What `ssh` makes of a configuration for one name.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Answer {
    /// The values that `ssh` would use, as `ssh -G` printed them.
    Values(Vec<(String, String)>),
    /// `ssh` refuses the configuration.
    Refused(Refusal),
    /// `ssh` did not end within [`LIMIT`].
    Late,
    /// `ssh` could not be asked: it is missing, too old, or ede has no usable
    /// place for its files. The text says why.
    Unavailable(String),
}

/// Runs the system's `ssh` for this Instance. Clones share one state.
#[derive(Clone, Default)]
pub(crate) struct Ssh(Arc<State>);

#[derive(Default)]
struct State {
    sources: OnceLock<Sources>,
    /// ede itself, which `ssh` starts for its questions. `None` when the
    /// system did not tell where it is.
    program: Option<PathBuf>,
    folder: Folder,
    /// The version of `ssh`, once it was asked and can be used.
    found: Mutex<Option<Found>>,
    /// Set when ede ends: nothing is started any more, and what runs is ended.
    closed: AtomicBool,
    /// The `ssh` processes that run to answer ede's own questions.
    running: AtomicUsize,
    /// Where the questions of `ssh` arrive.
    desk: ask::Desk,
    /// What the user types, and what is remembered of it.
    vault: Vault,
    /// The connections that are not at their end, also those that log in.
    connections: Mutex<Vec<Arc<connect::Shared>>>,
    /// The files that ede made on a server and could not remove.
    unfinished: Mutex<HashMap<Destination, files::Unfinished>>,
}

impl fmt::Debug for Ssh {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Ssh").finish_non_exhaustive()
    }
}

impl Ssh {
    /// Use the system's `ssh`, with ede's ssh folder beside the working files
    /// of this Instance. `program` is ede itself.
    pub(crate) fn new(folder: Folder, program: Option<PathBuf>) -> Self {
        Self(Arc::new(State {
            folder,
            program,
            ..State::default()
        }))
    }

    /// Use other programs and files than the user's, for tests.
    #[cfg(test)]
    pub(crate) fn with_sources(folder: Folder, sources: Sources) -> Self {
        Self::for_tests(folder, None, sources, Vault::for_tests(true))
    }

    /// The same, with a program that asks the questions of `ssh`.
    #[cfg(test)]
    fn for_tests(folder: Folder, program: Option<PathBuf>, sources: Sources, vault: Vault) -> Self {
        let state = State {
            folder,
            program,
            vault,
            ..State::default()
        };
        state.sources.set(sources).expect("a new value");
        Self(Arc::new(state))
    }

    fn sources(&self) -> &Sources {
        self.0.sources.get_or_init(Sources::of_user)
    }

    /// Which `ssh` there is. Asked once; an `ssh` that is missing or too old
    /// is looked for again the next time.
    pub(crate) fn found(&self) -> Found {
        let mut found = self.0.found.lock().unwrap_or_else(|lock| lock.into_inner());
        if let Some(found @ Found::Usable(_)) = &*found {
            return found.clone();
        }
        let mut command = Command::new(&self.sources().program);
        command.arg("-V");
        let now = Found::from_run(self.run(command, Instant::now() + LIMIT, &|| false));
        *found = Some(now.clone());
        now
    }

    /// The hosts of the user's ssh config, in the order `ssh` reads them.
    pub(crate) fn hosts(&self) -> Vec<Host> {
        let sources = self.sources();
        let user = sources.user.as_deref();
        user.map_or_else(Vec::new, |user| hosts::read(user, &sources.home))
    }

    /// Ask `ssh` what it would use for `name`, until `stop` says that nobody
    /// waits for the answer. Nothing connects.
    pub(crate) fn ask(&self, name: &str, config: &Config, stop: &dyn Fn() -> bool) -> Answer {
        self.ask_until(name, config, Instant::now() + LIMIT, stop)
    }

    fn ask_until(
        &self,
        name: &str,
        config: &Config,
        until: Instant,
        stop: &dyn Fn() -> bool,
    ) -> Answer {
        match self.resolve(name, config, &[], until, stop) {
            Ok(resolved) => Answer::Values(resolved.values),
            Err(answer) => answer,
        }
    }

    /// Ask `ssh` what it would use for `name`, and keep the file that it was
    /// asked with. `typed` are more arguments, for what the user typed.
    fn resolve(
        &self,
        name: &str,
        config: &Config,
        typed: &[String],
        until: Instant,
        stop: &dyn Fn() -> bool,
    ) -> Result<Resolved, Answer> {
        let version = match self.found() {
            Found::Usable(version) => version,
            other => return Err(Answer::Unavailable(other.problem().unwrap_or_default())),
        };
        // The name is the last argument, where a leading `-` would make it an
        // option. No name in ede has one; this is the last look before `ssh`.
        options::check_host(name).map_err(Answer::Unavailable)?;
        let mut place = Place::First;
        loop {
            let generated = self.generate(config, place).map_err(Answer::Unavailable)?;
            let mut command = Command::new(&self.sources().program);
            command.arg("-F").arg(generated.file.path());
            command.args(options::fixed(version));
            command.args(typed);
            command.args(["-G", name]);
            match self.run(command, until, stop) {
                // The first run also tells whether `ssh` reads its
                // configuration twice for this name.
                Ok(Ended::Exited {
                    success: true,
                    output,
                    messages,
                }) => {
                    if place == Place::First && probe::reads_twice(&messages) {
                        place = Place::Final;
                        continue;
                    }
                    return Ok(Resolved {
                        values: probe::values(&output),
                        file: generated.file,
                        place,
                        version,
                    });
                }
                Ok(Ended::Exited {
                    success: false,
                    messages,
                    ..
                }) => {
                    return Err(Answer::Refused(probe::refusal(
                        &messages,
                        generated.file.path(),
                        &generated.origins,
                    )));
                }
                Ok(Ended::Stopped) => return Err(Answer::Late),
                Err(error) => {
                    return Err(Answer::Unavailable(format!("ssh did not start: {error}")));
                }
            }
        }
    }

    /// Write the configuration file for `config`.
    fn generate(&self, config: &Config, place: Place) -> Result<Generated, String> {
        let sources = self.sources();
        let user = sources.user.as_deref().filter(|path| path.exists());
        let system = Some(&*sources.system).filter(|path| path.exists());
        let text = config.generate(user, system, place)?;
        let file = self
            .0
            .folder
            .write(&text.bytes)
            .map_err(|error| error.to_string())?;
        Ok(Generated {
            file,
            origins: text.origins,
        })
    }

    /// Let `ssh` check what `after` changes against `before`, ahead of saving
    /// it. Each new or changed target is checked, and the Global options when
    /// they or the general drop time changed. All of it ends within [`LIMIT`].
    ///
    /// Returns what the user should know although the change can be saved: that
    /// options were not checked, and why. An error is the first refusal.
    pub(crate) fn check(
        &self,
        before: &Config,
        after: &Config,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<Vec<String>, Refusal> {
        let mut names: Vec<(&str, Option<&str>)> = Vec::new();
        if before.options != after.options || before.drop_after != after.drop_after {
            names.push((NO_HOST, None));
        }
        names.extend(
            after
                .targets
                .iter()
                .filter(|target| !before.targets.contains(target))
                .map(|target| (target.name.as_str(), Some(target.name.as_str()))),
        );
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let until = Instant::now() + LIMIT;
        if let Some(problem) = self.found().problem() {
            return Ok(vec![format!("SSH options were not checked: {problem}")]);
        }
        let next = AtomicUsize::new(0);
        let refused = AtomicBool::new(false);
        let answers: Vec<OnceLock<Answer>> = names.iter().map(|_| OnceLock::new()).collect();
        thread::scope(|scope| {
            for _ in 0..names.len().min(CHECKS) {
                scope.spawn(|| {
                    while !refused.load(Ordering::Acquire) && !stop() {
                        let index = next.fetch_add(1, Ordering::AcqRel);
                        let Some((name, _)) = names.get(index) else {
                            break;
                        };
                        let answer = if Instant::now() < until {
                            self.ask_until(name, after, until, stop)
                        } else {
                            Answer::Late
                        };
                        if matches!(answer, Answer::Refused(_)) {
                            refused.store(true, Ordering::Release);
                        }
                        let _ = answers[index].set(answer);
                    }
                });
            }
        });
        let mut late = Vec::new();
        let mut notes = Vec::new();
        for ((name, target), answer) in names.iter().zip(answers) {
            match answer.into_inner() {
                Some(Answer::Refused(mut refusal)) => {
                    // A message about another file is about the target that
                    // was being checked.
                    if refusal.origin.is_none() {
                        refusal.origin = target.map(|name| Origin {
                            target: Some(name.to_owned()),
                            part: Part::Whole,
                        });
                    }
                    return Err(refusal);
                }
                Some(Answer::Late) => late.push(target.map_or("Global Options", |_| name)),
                Some(Answer::Unavailable(problem)) => {
                    let note = format!("SSH options were not checked: {problem}");
                    if !notes.contains(&note) {
                        notes.push(note);
                    }
                }
                Some(Answer::Values(_)) | None => {}
            }
        }
        if !late.is_empty() {
            let more = late.len().saturating_sub(NAMED);
            late.truncate(NAMED);
            let mut names = late.join(", ");
            if more > 0 {
                names.push_str(&format!(" and {more} more"));
            }
            notes.push(format!(
                "SSH options of {names} were not checked: {}",
                probe::NO_ANSWER
            ));
        }
        Ok(notes)
    }

    /// The locked memory of this Instance. Does not wait.
    pub(crate) fn vault(&self) -> &Vault {
        &self.0.vault
    }

    /// End what still runs, and wipe what the user typed. Nothing is started
    /// or written afterwards, so that the profile's registry can remove the
    /// ssh folder for good.
    pub(crate) fn close(&self) {
        self.0.closed.store(true, Ordering::Release);
        self.0.vault.close();
        self.end_connections();
        self.0.desk.close();
        // The thread that waits for an `ssh` looks at `closed` many times a
        // second and ends the process.
        let until = Instant::now() + Duration::from_millis(500);
        while self.0.running.load(Ordering::Acquire) > 0 && Instant::now() < until {
            thread::sleep(Duration::from_millis(2));
        }
        self.0.folder.close();
    }

    fn run(&self, command: Command, until: Instant, stop: &dyn Fn() -> bool) -> io::Result<Ended> {
        struct Running<'a>(&'a AtomicUsize);
        impl Drop for Running<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }
        self.0.running.fetch_add(1, Ordering::AcqRel);
        let _running = Running(&self.0.running);
        // Looked at after the count, so that `close` sees either this process
        // or one that was never started.
        let stop = || self.0.closed.load(Ordering::Acquire) || stop();
        if stop() {
            return Ok(Ended::Stopped);
        }
        probe::run(command, until, &stop)
    }
}

/// What `ssh` uses for a name, and the file that says so.
struct Resolved {
    values: Vec<(String, String)>,
    file: folder::Written,
    /// Where the Global options are in it.
    place: Place,
    version: probe::Version,
}

/// A generated file and what each of its lines came from.
struct Generated {
    file: folder::Written,
    origins: Vec<Option<Origin>>,
}

#[cfg(test)]
pub(crate) mod tests {
    //! ede's file for `ssh`, asked of the real `ssh`, and what ede does with an
    //! `ssh` that is missing, old, or does not answer.

    use super::options::{Options, Scope, Slot, Target};
    use super::*;
    use crate::working_folder::WorkingFolder;
    use std::{
        fs, os::unix::ffi::OsStrExt, os::unix::fs::MetadataExt, os::unix::fs::PermissionsExt,
        path::Path,
    };

    /// A profile, a home folder and a system's ssh config, all of this test's own.
    pub(crate) struct Fixture {
        root: tempfile::TempDir,
        /// The home folder.
        pub home: PathBuf,
        program: OsString,
        /// Whether the system lets ede lock memory.
        pub can_lock: bool,
        pub patience: Duration,
        pub silence: Duration,
        pub revival: Duration,
        pub reads_late: bool,
    }

    impl Fixture {
        /// With the computer's own `ssh`. `None`, and a line that says so, where
        /// there is none. The checks on GitHub have one and must not skip.
        pub(crate) fn real() -> Option<Self> {
            let fixture = Self::with("ssh");
            match fixture.ssh().found() {
                Found::Usable(_) => Some(fixture),
                found => {
                    let reason = found.problem().unwrap();
                    assert!(std::env::var_os("CI").is_none(), "{reason}");
                    eprintln!("Skipped: {reason}");
                    None
                }
            }
        }

        /// With a shell script in the place of `ssh`. `version` answers `-V`.
        pub(crate) fn script(version: &str, rest: &str) -> Self {
            let mut fixture = Self::with("");
            let text =
                format!("#!/bin/sh\nif [ \"$1\" = -V ]; then echo '{version}' >&2; exit; fi\n");
            fixture.program = fixture.program("ssh", &(text + rest)).into();
            fixture
        }

        /// Make a shell script, and return its path.
        pub(crate) fn program(&self, name: &str, text: &str) -> PathBuf {
            let program = self.root.path().join(name);
            test_server::make_program(&program, text);
            program
        }

        /// The folder of this test.
        pub(crate) fn root(&self) -> &Path {
            self.root.path()
        }

        /// With this program in the place of `ssh`.
        pub(crate) fn with(program: &str) -> Self {
            // Not below `TMPDIR`, which on a Mac is too long for the ssh folder.
            let root = tempfile::Builder::new()
                .prefix("e")
                .rand_bytes(4)
                .tempdir_in("/tmp")
                .unwrap();
            let home = root.path().join("home");
            fs::create_dir_all(home.join(".ssh")).unwrap();
            fs::create_dir_all(root.path().join("i/work")).unwrap();
            Self {
                root,
                home,
                program: program.into(),
                can_lock: true,
                patience: PATIENCE,
                silence: SILENCE,
                revival: REVIVAL,
                reads_late: false,
            }
        }

        /// Write the user's ssh config.
        pub(crate) fn user(&self, text: &str) {
            write(&self.home.join(".ssh/config"), text);
        }

        /// Write the system's ssh config.
        fn system(&self, text: &str) {
            write(&self.root.path().join("system"), text);
        }

        pub(crate) fn ssh(&self) -> Ssh {
            Ssh::for_tests(
                Folder::within(
                    WorkingFolder::at(self.root.path().join("i/work")),
                    None,
                    &self.home,
                ),
                Some(self.helper()),
                Sources {
                    program: self.program.clone(),
                    user: Some(self.home.join(".ssh/config")),
                    system: self.root.path().join("system"),
                    home: self.home.clone(),
                    patience: self.patience,
                    silence: self.silence,
                    revival: self.revival,
                    reads_late: self.reads_late,
                },
                Vault::for_tests(self.can_lock),
            )
        }

        /// ede as the program that asks the questions of `ssh`. Only the test
        /// program is there, which is told to be it. What the helper prints
        /// leaves by another way than what the test program prints.
        pub(crate) fn helper(&self) -> PathBuf {
            let path = self.root.path().join("helper");
            if path.exists() {
                return path;
            }
            let program = std::env::current_exe().unwrap();
            let text = format!(
                "#!/bin/sh\nEDE_TEST_QUESTION=$1 exec '{}' --exact --nocapture \
                 ssh::ask::tests::be_the_helper 3>&1 >/dev/null 2>&1\n",
                program.display()
            );
            self.program("helper", &text)
        }

        /// The files that are left in ede's ssh folder.
        pub(crate) fn left(&self) -> usize {
            fs::read_dir(self.root.path().join("i/s")).map_or(0, Iterator::count)
        }

        /// What `ssh` would use, as one value for each key that is given once.
        fn values(&self, name: &str, config: &Config) -> Values {
            match self.ssh().ask(name, config, &|| false) {
                Answer::Values(values) => Values(values),
                other => panic!("{other:?}"),
            }
        }

        /// The text of the generated file for this place.
        fn text(&self, config: &Config, place: Place) -> String {
            let generated = self.ssh().generate(config, place).unwrap();
            fs::read_to_string(generated.file.path()).unwrap()
        }
    }

    /// Only the user may write to a file that `ssh` reads.
    fn write(path: &Path, text: &str) {
        fs::write(path, text).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    struct Values(Vec<(String, String)>);

    impl Values {
        fn all(&self, key: &str) -> Vec<&str> {
            self.0
                .iter()
                .filter(|(other, _)| other == key)
                .map(|(_, value)| value.as_str())
                .collect()
        }

        /// The one value of `key`, or nothing.
        fn get(&self, key: &str) -> &str {
            match self.all(key)[..] {
                [] => "",
                [value] => value,
                ref more => panic!("{key}: {more:?}"),
            }
        }
    }

    fn options(entries: &[(&str, &str)]) -> Options {
        let mut options = Options::default();
        for (key, value) in entries {
            options.add(key, value, Scope::Global).unwrap();
        }
        options
    }

    fn target(name: &str) -> Target {
        Target {
            name: name.into(),
            ..Target::default()
        }
    }

    fn config(targets: impl Into<Vec<Target>>, global: &[(&str, &str)]) -> Config {
        Config {
            targets: targets.into(),
            options: options(global),
            drop_after: 45,
        }
    }

    /// C2: for each parameter, the first of the four places that sets it wins, in
    /// every combination of places.
    #[test]
    fn the_first_place_that_sets_a_value_wins() {
        let Some(fixture) = Fixture::real() else {
            return;
        };
        // Port, Ciphers, StrictHostKeyChecking and its name in the answer, the
        // interval, and a key file, for each of the places in order.
        let places = [
            ("1001", "aes128-ctr", "accept-new", "accept-new", 10, "/k/1"),
            ("1002", "aes192-ctr", "yes", "true", 20, "/k/2"),
            ("1003", "aes256-ctr", "no", "false", 30, "/k/3"),
            ("1004", "aes128-gcm@openssh.com", "ask", "ask", 15, "/k/4"),
        ];
        let lines = |place: usize| {
            let (port, ciphers, strict, _, interval, key) = places[place];
            format!(
                "Host web1\nPort {port}\nCiphers {ciphers}\nStrictHostKeyChecking {strict}\n\
                 ServerAliveInterval {interval}\nIdentityFile {key}\n"
            )
        };
        for set in 0..16_u32 {
            let is_set = |place: usize| set & (1 << place) != 0;
            let entries = |place: usize| {
                let (port, ciphers, strict, _, _, key) = places[place];
                [
                    ("Ciphers", ciphers),
                    ("StrictHostKeyChecking", strict),
                    ("IdentityFile", key),
                    ("Port", port),
                ]
            };
            let mut web1 = target("web1");
            if is_set(0) {
                web1.port = Some(places[0].0.parse().unwrap());
                web1.drop_after = Some(places[0].4 * 3);
                web1.options = options(&entries(0)[..3]);
            }
            fixture.user(&if is_set(1) { lines(1) } else { String::new() });
            fixture.system(&if is_set(2) { lines(2) } else { String::new() });
            let global = if is_set(3) {
                entries(3).to_vec()
            } else {
                vec![]
            };
            // The target of another name changes nothing.
            let mut other = target("web2");
            other.port = Some(9);
            other.options = options(&[("Ciphers", "aes128-cbc"), ("IdentityFile", "/k/9")]);
            let values = fixture.values("web1", &config([other, web1], &global));
            let first = (0..4).find(|place| is_set(*place));
            let expected = first.map(|place| places[place]);
            assert_eq!(values.get("port"), expected.map_or("22", |x| x.0), "{set}");
            assert_eq!(
                values.get("stricthostkeychecking"),
                expected.map_or("ask", |x| x.3),
                "{set}"
            );
            if let Some(expected) = expected {
                assert_eq!(values.get("ciphers"), expected.1, "{set}");
            }
            assert_eq!(
                values.get("serveraliveinterval"),
                // The general drop time is always there.
                expected.unwrap_or(places[3]).4.to_string(),
                "{set}"
            );
            assert_eq!(values.get("serveralivecountmax"), "3");
            assert_eq!(values.get("connecttimeout"), "15");
            let keys: Vec<_> = (0..4)
                .filter(|place| is_set(*place))
                .map(|place| places[place].5)
                .collect();
            if !keys.is_empty() {
                assert_eq!(values.all("identityfile"), keys, "{set}");
            }
        }
        // Neither file has to exist.
        fs::remove_file(fixture.home.join(".ssh/config")).unwrap();
        fs::remove_file(fixture.root.path().join("system")).unwrap();
        let values = fixture.values("web1", &config([], &[("Port", "1004")]));
        assert_eq!(values.get("port"), "1004");
        assert_eq!(fixture.left(), 0);
    }

    /// The `ssh` of a jump host waits without an end for the server behind it, unless
    /// the user has set a limit.
    #[test]
    fn a_login_through_a_jump_host_has_no_limit_of_ede() {
        let Some(fixture) = Fixture::real() else {
            return;
        };
        let limit = |global: &[(&str, &str)], user: &str| {
            fixture.user(user);
            let config = config([target("jump")], global).without_limit();
            fixture
                .values("jump", &config)
                .get("connecttimeout")
                .to_owned()
        };
        assert_eq!(limit(&[], ""), "0");
        assert_eq!(limit(&[], "Match final all\nPort 1002\n"), "0");
        assert_eq!(limit(&[], "Host *\nConnectTimeout 7\n"), "7");
        assert_eq!(limit(&[("connecttimeout", "9")], ""), "9");
    }

    /// C2: when the user's ssh config makes `ssh` read it twice, what only the
    /// second reading gives still wins over ede's Global options.
    #[test]
    fn values_of_the_second_reading_win_over_global_options() {
        let Some(fixture) = Fixture::real() else {
            return;
        };
        let global = [("Port", "1004"), ("Compression", "yes")];
        fixture.user("Match final all\nServerAliveInterval 60\nPort 1002\n");
        let config = config([target("web1")], &global);
        let values = fixture.values("web1", &config);
        assert_eq!(values.get("serveraliveinterval"), "60");
        assert_eq!(values.get("port"), "1002");
        assert_eq!(values.get("compression"), "yes");
        assert_eq!(values.get("connecttimeout"), "15");

        // `localhost` is a name that every computer can look up, so that `ssh`
        // makes a full name of it: the name itself.
        fixture.user(
            "CanonicalizeHostname yes\nMatch canonical host localhost\nServerAliveInterval 60\n",
        );
        let values = fixture.values("localhost", &config);
        assert_eq!(values.get("serveraliveinterval"), "60");
        assert_eq!(values.get("port"), "1004");

        // Without either, `ssh` reads once, and a block for the second reading
        // stays without effect, as in a terminal.
        fixture.user("Match canonical\nServerAliveInterval 60\n");
        let values = fixture.values("web1", &config);
        assert_eq!(values.get("serveraliveinterval"), "15");
        assert_eq!(values.get("compression"), "yes");
    }

    /// C2: a Global option can be what makes `ssh` read twice. It then has to be
    /// read the first time, and the user's ssh config still wins over it.
    #[test]
    fn a_global_option_can_ask_for_the_second_reading() {
        let Some(fixture) = Fixture::real() else {
            return;
        };
        let config = config([], &[("CanonicalizeHostname", "yes"), ("Port", "1004")]);
        fixture.user("Match canonical host localhost\nPort 1002\n");
        let values = fixture.values("localhost", &config);
        assert_eq!(values.get("canonicalizehostname"), "true");
        assert_eq!(values.get("port"), "1002");
        fixture.user("Host localhost\nCanonicalizeHostname no\n");
        let values = fixture.values("localhost", &config);
        assert_eq!(values.get("canonicalizehostname"), "false");
        assert_eq!(values.get("port"), "1004");
    }

    /// C2: the second `ssh` that `ssh` starts for a jump host gets the same file.
    /// It finds the target of that name there.
    #[test]
    fn a_jump_host_can_be_a_target() {
        let Some(fixture) = Fixture::real() else {
            return;
        };
        let mut inner = target("inner");
        inner.options = options(&[("ProxyJump", "bastion")]);
        let mut bastion = target("bastion");
        bastion.host = Some("bastion.example.com".into());
        bastion.port = Some(2222);
        bastion.user = Some("jump".into());
        let config = config([inner, bastion], &[]);
        let values = fixture.values("inner", &config);
        assert_eq!(values.get("proxyjump"), "bastion");
        let generated = fixture.ssh().generate(&config, Place::First).unwrap();
        // As `ssh` does it: only the file, none of ede's arguments.
        let output = Command::new("ssh")
            .arg("-F")
            .arg(generated.file.path())
            .args(["-G", "bastion"])
            .output()
            .unwrap();
        let values = Values(probe::values(&output.stdout));
        assert_eq!(values.get("hostname"), "bastion.example.com");
        assert_eq!(values.get("port"), "2222");
        assert_eq!(values.get("user"), "jump");
    }

    /// C2: the file for one target has the others too, since one of them can be
    /// its jump host.
    #[test]
    fn the_file_for_a_target_has_all_targets() {
        let fixture = Fixture::script("OpenSSH_9.6", "cp \"$2\" \"$0.file\"\n");
        let config = config([target("inner"), target("bastion")], &[]);
        let answer = fixture.ssh().ask("inner", &config, &|| false);
        assert!(matches!(answer, Answer::Values(_)), "{answer:?}");
        let file = fs::read_to_string(fixture.root.path().join("ssh.file")).unwrap();
        let hosts: Vec<_> = file.lines().filter(|line| line.contains("Host ")).collect();
        assert_eq!(hosts[..2], ["Host inner", "Host bastion"]);
    }

    /// C2: a home folder with a blank in its name is no obstacle. One with a
    /// character that `ssh` gives a meaning is refused, not misread.
    #[test]
    fn the_ssh_config_can_be_in_a_folder_with_a_blank() {
        let Some(mut fixture) = Fixture::real() else {
            return;
        };
        for (name, works) in [
            ("a b", true),
            ("a  'b#", true),
            ("ä", true),
            ("a*b", false),
            ("a\"b", false),
            ("a\\b", false),
            ("a%b", false),
            ("a$b", false),
        ] {
            fixture.home = fixture.root.path().join(name);
            fs::create_dir_all(fixture.home.join(".ssh")).unwrap();
            fixture.user("Host web1\nPort 1002\n");
            let answer = Ssh::with_sources(
                Folder::new(WorkingFolder::at(fixture.root.path().join("i/work"))),
                fixture.ssh().sources().clone(),
            )
            .ask("web1", &config([], &[]), &|| false);
            match answer {
                Answer::Values(values) if works => {
                    assert_eq!(Values(values).get("port"), "1002", "{name}");
                }
                Answer::Unavailable(reason) if !works => assert_eq!(
                    reason,
                    format!(
                        "ssh cannot include {}: its name holds a character with a special \
                         meaning. ede needs a plain path to your ssh config.",
                        fixture.home.join(".ssh/config").display()
                    )
                ),
                other => panic!("{name}: {other:?}"),
            }
        }
    }

    /// C3: which drop time wins, and what `ssh` makes of it.
    #[test]
    fn a_targets_drop_time_wins_and_the_general_one_comes_last() {
        let Some(fixture) = Fixture::real() else {
            return;
        };
        let mut nas = target("nas");
        nas.drop_after = Some(20);
        let mut config = config([nas], &[]);
        fixture.user("Host nas\nServerAliveInterval 60\nServerAliveCountMax 5\nHost web1\nServerAliveInterval 20\n");
        let times = |name: &str, config: &Config| {
            let values = fixture.values(name, config);
            (
                values.get("serveraliveinterval").to_owned(),
                values.get("serveralivecountmax").to_owned(),
            )
        };
        assert_eq!(times("nas", &config), ("7".into(), "3".into()));
        // Only the interval is the user's; the count comes from ede.
        assert_eq!(times("web1", &config), ("20".into(), "3".into()));
        assert_eq!(times("else", &config), ("15".into(), "3".into()));
        config.drop_after = 5;
        assert_eq!(times("else", &config), ("2".into(), "3".into()));
        config.targets[0].drop_after = None;
        assert_eq!(times("nas", &config), ("60".into(), "5".into()));
    }

    /// C4: what ede sets itself wins over the ssh config.
    #[test]
    fn an_ssh_config_does_not_change_what_ede_sets() {
        let Some(fixture) = Fixture::real() else {
            return;
        };
        let config = config([], &[]);
        fixture.user(
            "RemoteCommand rm -rf /\nRequestTTY force\nLocalForward 1000 localhost:1\n\
             RemoteForward 1001 localhost:1\nDynamicForward 1002\nForwardX11 yes\n\
             ForwardAgent yes\nPermitLocalCommand yes\nLocalCommand touch /tmp/x\n\
             EscapeChar ~\nLogLevel QUIET\nLogVerbose *:*:*\n",
        );
        let values = fixture.values("web1", &config);
        for (key, expected) in [
            ("remotecommand", &["", "none"][..]),
            ("requesttty", &["false", "no"]),
            ("clearallforwardings", &["yes"]),
            ("forwardx11", &["no"]),
            ("forwardagent", &["no"]),
            ("permitlocalcommand", &["no"]),
            ("escapechar", &["none"]),
            ("loglevel", &["DEBUG", "DEBUG1"]),
            ("logverbose", &["", "none"]),
            ("localforward", &[""]),
            ("remoteforward", &[""]),
            ("dynamicforward", &[""]),
        ] {
            let value = values.get(key);
            assert!(expected.contains(&value), "{key}: {value}");
        }
        let Found::Usable(version) = fixture.ssh().found() else {
            unreachable!()
        };
        if version >= probe::Version::new(8, 7) {
            fixture.user("StdinNull yes\nForkAfterAuthentication yes\n");
            let values = fixture.values("web1", &config);
            assert_eq!(values.get("stdinnull"), "no");
            assert_eq!(values.get("forkafterauthentication"), "no");
        }
    }

    /// C9: ede writes a value as it was typed, so it means what the same line in
    /// an ssh config means.
    #[test]
    fn a_value_means_what_it_means_in_an_ssh_config() {
        let Some(fixture) = Fixture::real() else {
            return;
        };
        for (key, value) in [
            ("UserKnownHostsFile", "\"/a b/known\" /c # mine"),
            ("UserKnownHostsFile", "/a\\\\b '/c d'"),
            ("SetEnv", "A=\"x y\" B='#1'"),
            ("ProxyCommand", "  nc -x \"p q\" %h %p # not a comment"),
            ("IdentityFile", "\"~/my key\""),
            ("HostKeyAlias", "name # note"),
        ] {
            let mut web1 = target("web1");
            web1.options = options(&[(key, value)]);
            fixture.user("");
            let line = format!("\n    {key} {value}\n");
            let ours = config([web1], &[]);
            assert!(fixture.text(&ours, Place::First).contains(&line));
            let from_ede = fixture.values("web1", &ours);
            fixture.user(&format!("Host web1{line}"));
            let from_user = fixture.values("web1", &config([], &[]));
            assert_eq!(from_ede.0, from_user.0, "{key} {value}");
            assert!(!from_ede.all(&key.to_ascii_lowercase()).is_empty());
        }
    }

    /// C6: each fault is refused with the words of `ssh`, and leads to its row.
    #[test]
    fn a_refusal_of_ssh_leads_to_its_row() {
        let Some(fixture) = Fixture::real() else {
            return;
        };
        fixture.user("Host web1\n");
        let before = config([target("a")], &[("Compression", "yes")]);
        let slot = |setting| Part::Option(Slot { setting, value: 0 });
        let check = |after: &Config| fixture.ssh().check(&before, after, &|| false);
        assert_eq!(check(&before), Ok(vec![]));
        for (key, value, words) in [
            (
                "NoSuchOption",
                "yes",
                "Bad configuration option: nosuchoption",
            ),
            ("Ciphers", "rot13", "Bad SSH2 cipher spec 'rot13'."),
            (
                "StrictHostKeyChecking",
                "maybe",
                "unsupported option \"maybe\".",
            ),
        ] {
            let mut after = before.clone();
            after.targets.push(target("b"));
            after.targets[1].options = options(&[("AddKeysToAgent", "yes"), (key, value)]);
            let refusal = check(&after).unwrap_err();
            assert_eq!(
                refusal.origin,
                Some(Origin {
                    target: Some("b".into()),
                    part: slot(1),
                })
            );
            assert_eq!(refusal.text, format!("ssh: {words}"));
            after.targets[1].options = options(&[("AddKeysToAgent", "yes")]);
            assert_eq!(check(&after), Ok(vec![]));

            let mut after = before.clone();
            after.options = options(&[(key, value)]);
            let refusal = check(&after).unwrap_err();
            assert_eq!(
                refusal.origin,
                Some(Origin {
                    target: None,
                    part: slot(0),
                })
            );
            assert_eq!(refusal.text, format!("ssh: {words}"));
        }
        // A fault in the user's own file is shown with the target that was asked
        // for, or with none.
        fixture.user("Host web1\nCiphers rot13\n");
        let mut after = before.clone();
        after.targets[0].port = Some(1);
        let refusal = check(&after).unwrap_err();
        assert_eq!(
            refusal.origin,
            Some(Origin {
                target: Some("a".into()),
                part: Part::Whole,
            })
        );
        let file = fixture.home.join(".ssh/config");
        assert_eq!(
            refusal.text,
            format!(
                "ssh: {} line 2: Bad SSH2 cipher spec 'rot13'.",
                file.display()
            )
        );
        let mut after = before.clone();
        after.drop_after = 60;
        assert_eq!(check(&after).unwrap_err().origin, None);
        // What did not change is not checked, and a target that goes away needs
        // no check.
        let mut after = before.clone();
        after.targets.clear();
        assert_eq!(check(&after), Ok(vec![]));
        assert_eq!(fixture.left(), 0);
    }

    /// C5: a name can not become an option of `ssh`, even if the rules of the
    /// settings were passed by.
    #[test]
    fn a_name_never_reaches_ssh_as_an_option() {
        let fixture = Fixture::script("OpenSSH_9.6", "echo \"$@\" > \"$0.args\"\necho host x\n");
        let arguments = fixture.root.path().join("ssh.args");
        for name in ["-oProxyCommand=touch x", "-V", "", "-"] {
            let answer = fixture.ssh().ask(name, &config([], &[]), &|| false);
            assert!(matches!(answer, Answer::Unavailable(_)), "{answer:?}");
            assert!(!arguments.exists(), "{name}");
        }
        fixture.values("web1", &config([], &[]));
        let arguments = fs::read_to_string(arguments).unwrap();
        assert!(arguments.ends_with(" -G web1\n"), "{arguments}");
    }

    /// C7: an `ssh` that can not be used is named, and does not keep the settings
    /// from being saved.
    #[test]
    fn settings_can_be_saved_without_an_ssh() {
        let before = config([], &[]);
        let after = config([target("a"), target("b")], &[("Foo", "x")]);
        for (fixture, words) in [
            (
                Fixture::with("/nonexistent/ssh"),
                "SSH options were not checked: ssh was not found",
            ),
            (
                Fixture::script("OpenSSH_7.9p1, x", "touch \"$0.ran\""),
                "SSH options were not checked: OpenSSH 8.5 or newer is needed. \
                 Found: OpenSSH_7.9p1, x",
            ),
            (
                Fixture::script("OpenSSH_8.4p1, x", "touch \"$0.ran\""),
                "SSH options were not checked: OpenSSH 8.5 or newer is needed. \
                 Found: OpenSSH_8.4p1, x",
            ),
        ] {
            let ssh = fixture.ssh();
            assert_eq!(
                ssh.check(&before, &after, &|| false),
                Ok(vec![words.into()])
            );
            assert!(matches!(
                ssh.ask("a", &after, &|| false),
                Answer::Unavailable(_)
            ));
            assert!(!fixture.root.path().join("ssh.ran").exists());
        }
    }

    /// C7: each version gets the options that it knows, and one that was missing
    /// is found as soon as it is there.
    #[test]
    fn a_version_is_asked_for_once_and_gets_what_it_knows() {
        let script = "echo \"$@\" > \"$0.args\"\necho host x\n";
        for (version, newer) in [("OpenSSH_8.5p1", false), ("OpenSSH_8.7p1", true)] {
            let fixture = Fixture::script(version, script);
            fixture.values("web1", &config([], &[]));
            let arguments = fs::read_to_string(fixture.root.path().join("ssh.args")).unwrap();
            assert_eq!(arguments.contains("StdinNull=no"), newer);
            assert_eq!(arguments.contains("ForkAfterAuthentication=no"), newer);
            assert!(arguments.contains("-o RemoteCommand=none "));
        }

        let fixture = Fixture::script("OpenSSH_9.6", script);
        let program = fixture.root.path().join("ssh");
        let hidden = fixture.root.path().join("hidden");
        fs::rename(&program, &hidden).unwrap();
        let ssh = fixture.ssh();
        assert_eq!(ssh.found(), Found::Missing);
        fs::rename(&hidden, &program).unwrap();
        assert!(matches!(ssh.found(), Found::Usable(_)));
        fs::rename(&program, &hidden).unwrap();
        assert!(matches!(ssh.found(), Found::Usable(_)));
        assert!(matches!(
            ssh.ask("web1", &config([], &[]), &|| false),
            Answer::Unavailable(_)
        ));
    }

    /// C7: an `ssh` that does not answer is ended with what it started. The
    /// change is saved, and the user is told what was not checked.
    #[test]
    fn an_ssh_that_does_not_answer_is_ended() {
        let fixture = Fixture::script(
            "OpenSSH_9.6",
            "for name; do :; done\nif [ $name = quick ]; then exit; fi\necho $$ >> \"$0.runs\"\nsleep 60\n",
        );
        let quick = || target("quick");
        let before = config([], &[]);
        let after = config([target("a"), quick(), target("b")], &[]);
        let started = Instant::now();
        assert_eq!(
            fixture.ssh().check(&before, &after, &|| false),
            Ok(vec![
                "SSH options of a, b were not checked: ssh did not answer in 5 seconds".into()
            ])
        );
        // Both at the same time.
        let took = started.elapsed();
        assert!(took >= LIMIT && took < LIMIT * 2, "{took:?}");
        assert_eq!(runs(&fixture).len(), 2);
        for pid in runs(&fixture) {
            assert!(nix::sys::signal::kill(pid, None).is_err());
        }
        assert_eq!(fixture.left(), 0);
    }

    /// The limit is for a whole check, however many targets changed.
    #[test]
    fn many_targets_share_one_limit() {
        let fixture = Fixture::script("OpenSSH_9.6", "echo $$ >> \"$0.runs\"\nsleep 60\n");
        let many: Vec<_> = (0..12).map(|n| target(&format!("t{n}"))).collect();
        let before = config([], &[]);
        let started = Instant::now();
        assert_eq!(
            fixture.ssh().check(&before, &config(many, &[]), &|| false),
            Ok(vec![
                "SSH options of t0, t1, t2 and 9 more were not checked: \
                 ssh did not answer in 5 seconds"
                    .into()
            ])
        );
        let took = started.elapsed();
        assert!(took >= LIMIT && took < LIMIT * 2, "{took:?}");
        assert_eq!(runs(&fixture).len(), 4);
    }

    /// A user without an account record has no ssh config, and least of all one in
    /// the folder that ede was started in.
    #[test]
    fn there_can_be_no_ssh_config() {
        let of = |account: Option<&str>, home: Option<&str>| {
            let sources = Sources::of(account.map(Into::into), home.map(Into::into));
            (sources.user, sources.home)
        };
        let file = || Some(PathBuf::from("/home/a/.ssh/config"));
        assert_eq!(of(Some("/home/a"), Some("/b")), (file(), "/b".into()));
        for home in [None, Some("")] {
            assert_eq!(of(Some("/home/a"), home), (file(), "/home/a".into()));
        }
        for account in [None, Some(""), Some("a")] {
            assert_eq!(of(account, Some("/b")), (None, "/b".into()));
            assert_eq!(of(account, None), (None, "".into()));
        }

        let fixture = Fixture::script("OpenSSH_9.6", "cp \"$2\" \"$0.file\"\n");
        fixture.user("Host web1\n");
        let mut sources = fixture.ssh().sources().clone();
        sources.user = None;
        let folder = Folder::within(
            WorkingFolder::at(fixture.root.path().join("i/work")),
            None,
            &fixture.home,
        );
        let ssh = Ssh::with_sources(folder, sources);
        assert_eq!(ssh.hosts(), []);
        ssh.ask("nas", &config([target("nas")], &[]), &|| false);
        let file = fs::read_to_string(fixture.root.path().join("ssh.file")).unwrap();
        assert!(
            file.contains("Host nas") && !file.contains("Include"),
            "{file}"
        );
    }

    fn runs(fixture: &Fixture) -> Vec<nix::unistd::Pid> {
        fs::read_to_string(fixture.root.path().join("ssh.runs"))
            .unwrap_or_default()
            .lines()
            .map(|line| nix::unistd::Pid::from_raw(line.parse().unwrap()))
            .collect()
    }

    /// When ede ends, what runs is ended at once, and nothing starts any more.
    #[test]
    fn quitting_ends_what_runs() {
        let fixture = Fixture::script("OpenSSH_9.6", "echo $$ >> \"$0.runs\"\nsleep 60\n");
        let ssh = fixture.ssh();
        let asking = {
            let ssh = ssh.clone();
            thread::spawn(move || ssh.ask("web1", &config([], &[]), &|| false))
        };
        let deadline = crate::test_support::deadline();
        while runs(&fixture).is_empty() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        let started = Instant::now();
        ssh.close();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(nix::sys::signal::kill(runs(&fixture)[0], None).is_err());
        assert_eq!(asking.join().unwrap(), Answer::Late);
        assert_eq!(fixture.left(), 0);
        // The registry removes the folder now. Nothing makes a new one.
        let instance = fixture.root.path().join("i");
        folder::remove(&instance).unwrap();
        let answer = ssh.ask("web1", &config([], &[]), &|| false);
        assert!(matches!(answer, Answer::Unavailable(_)), "{answer:?}");
        assert_eq!(runs(&fixture).len(), 1);
        assert!(!instance.join("s").exists());
    }

    /// At most four run at the same time, and the first refusal ends the check.
    #[test]
    fn a_check_of_many_targets_shares_the_work() {
        let fixture = Fixture::script(
            "OpenSSH_9.6",
            "echo $$ >> \"$0.runs\"\nmkdir \"$0.now.$$\"\nls -d \"$0\".now.* | wc -l >> \"$0.count\"\n\
             sleep 0.05\nrmdir \"$0.now.$$\"\n",
        );
        let many: Vec<_> = (0..12).map(|n| target(&format!("t{n}"))).collect();
        let before = config([], &[]);
        let after = config(many.clone(), &[]);
        assert_eq!(fixture.ssh().check(&before, &after, &|| false), Ok(vec![]));
        assert_eq!(runs(&fixture).len(), 12);
        let count = fs::read_to_string(fixture.root.path().join("ssh.count")).unwrap();
        let most = count
            .lines()
            .map(|line| line.trim().parse::<usize>().unwrap());
        assert!((2..=4).contains(&most.max().unwrap()), "{count}");
        // Only what changed is asked about.
        let mut again = after.clone();
        again.targets[3].port = Some(1);
        again.targets.remove(5);
        fixture.ssh().check(&after, &again, &|| false).unwrap();
        assert_eq!(runs(&fixture).len(), 13);

        let fixture = Fixture::script(
            "OpenSSH_9.6",
            "echo $$ >> \"$0.runs\"\necho \"$2 line 1: no\" >&2\nexit 255\n",
        );
        let refusal = fixture.ssh().check(&before, &after, &|| false).unwrap_err();
        assert_eq!(refusal.text, "ssh: no");
        assert_eq!(refusal.origin.unwrap().target.as_deref(), Some("t0"));
        assert!(runs(&fixture).len() <= 4);
    }

    /// C8: everything here leaves the user's ssh config alone.
    #[test]
    fn the_ssh_config_is_never_changed() {
        let Some(fixture) = Fixture::real() else {
            return;
        };
        let included = fixture.home.join(".ssh/more");
        fixture.user(&format!(
            "Include \"{}\"\nHost web1\nUser rt\n",
            included.display()
        ));
        write(&included, "Host web2\nUser rt\n");
        let files = [fixture.home.join(".ssh/config"), included];
        let state = || {
            files.clone().map(|file| {
                let meta = fs::metadata(&file).unwrap();
                (
                    fs::read(&file).unwrap(),
                    meta.len(),
                    (meta.mtime(), meta.mtime_nsec(), meta.ctime_nsec()),
                    (meta.ino(), meta.mode()),
                )
            })
        };
        for file in &files {
            fs::set_permissions(file, fs::Permissions::from_mode(0o400)).unwrap();
        }
        let before = state();
        let ssh = fixture.ssh();
        let names: Vec<_> = ssh.hosts().into_iter().map(|host| host.name).collect();
        assert_eq!(names, ["web2", "web1"]);
        let empty = config([], &[]);
        let after = config([target("web1"), target("new")], &[("Compression", "yes")]);
        assert_eq!(ssh.check(&empty, &after, &|| false), Ok(vec![]));
        assert_eq!(ssh.check(&after, &empty, &|| false), Ok(vec![]));
        for name in ["web1", "web2", "new"] {
            assert_eq!(fixture.values(name, &after).get("compression"), "yes");
        }
        assert_eq!(state(), before);
        let mut inside: Vec<_> = fs::read_dir(fixture.home.join(".ssh"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        inside.sort();
        assert_eq!(inside, ["config", "more"]);
    }

    /// C8: only the module for ede's ssh folder has calls that write.
    #[test]
    fn only_the_ssh_folder_is_written_to() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = vec![root.join("ssh.rs")];
        files.extend(
            fs::read_dir(root.join("ssh"))
                .unwrap()
                .map(|entry| entry.unwrap().path()),
        );
        // The server of the tests is in no program.
        let own = fs::read_to_string(&files[0]).unwrap();
        assert!(own.contains("#[cfg(test)]\npub(crate) mod test_server;"));
        let mut looked_at = 0;
        for file in files {
            if file.ends_with("folder.rs") || file.ends_with("test_server.rs") {
                continue;
            }
            // Only tests have a folder of their own.
            if file.is_dir() {
                let inside = fs::read_dir(&file).unwrap();
                let inside: Vec<_> = inside.map(|entry| entry.unwrap().file_name()).collect();
                assert_eq!(inside, ["tests.rs"], "{}", file.display());
                continue;
            }
            looked_at += 1;
            let text = fs::read_to_string(&file).unwrap();
            let text = text.split("mod tests {").next().unwrap();
            for call in [
                "fs::write",
                "fs::copy",
                "fs::rename",
                "fs::remove",
                "fs::create",
                "fs::set_",
                "fs::hard_link",
                "symlink(",
                ".write(true)",
                ".append(true)",
                ".create(",
                ".create_new(",
                "File::create",
                "write_all",
                "write!",
                "DirBuilder",
                "tempfile",
                "O_WRONLY",
                "O_RDWR",
                "set_len",
            ] {
                assert!(!text.contains(call), "{}: {call}", file.display());
            }
        }
        assert!(looked_at >= 4);
    }

    /// The path of the generated file can hold no byte that a shell or `ssh`
    /// gives a meaning.
    #[test]
    fn the_path_of_the_file_is_plain() {
        let fixture = Fixture::with("ssh");
        let generated = fixture
            .ssh()
            .generate(&config([], &[]), Place::First)
            .unwrap();
        let path = generated.file.path().as_os_str().as_bytes();
        assert!(path.len() <= 80);
        assert!(
            path.iter()
                .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(byte))
        );
    }
}
