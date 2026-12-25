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
//! - [`options`]: targets and options, the rules for them, and the text of the
//!   generated file. Reads and writes nothing.
//! - [`hosts`]: the names of the hosts in the user's ssh config.
//! - [`folder`]: the private folder with a short, plain path that the
//!   generated files are in.
//! - [`probe`]: runs `ssh -V` and `ssh -G` with a time limit, and finds the
//!   option that a message of `ssh` is about.
//!
//! [`Ssh`] ties them together. All of its calls wait for a program or a file
//! and belong on a thread of their own. No type here depends on the interface.
//!
//! ede never writes to the user's ssh config. The only place in this module
//! that writes is [`folder`], in ede's own folder.

pub(crate) mod folder;
pub(crate) mod hosts;
pub(crate) mod options;
pub(crate) mod probe;

use folder::Folder;
use hosts::Host;
use nix::unistd::{User, getuid};
use options::{Config, Origin, Part, Place};
use probe::{Ended, Found, LIMIT, Refusal};
use std::{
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
    folder: Folder,
    /// The version of `ssh`, once it was asked and can be used.
    found: Mutex<Option<Found>>,
    /// Set when ede ends: nothing is started any more, and what runs is ended.
    closed: AtomicBool,
    /// The `ssh` processes that run.
    running: AtomicUsize,
}

impl fmt::Debug for Ssh {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Ssh").finish_non_exhaustive()
    }
}

impl Ssh {
    /// Use the system's `ssh`, with ede's ssh folder beside the working files
    /// of this Instance.
    pub(crate) fn new(folder: Folder) -> Self {
        Self(Arc::new(State {
            folder,
            ..State::default()
        }))
    }

    /// Use other programs and files than the user's, for tests.
    #[cfg(test)]
    pub(crate) fn with_sources(folder: Folder, sources: Sources) -> Self {
        let ssh = Self::new(folder);
        ssh.0.sources.set(sources).expect("a new value");
        ssh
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
        let version = match self.found() {
            Found::Usable(version) => version,
            other => return Answer::Unavailable(other.problem().unwrap_or_default()),
        };
        // The name is the last argument, where a leading `-` would make it an
        // option. No name in ede has one; this is the last look before `ssh`.
        if let Err(reason) = options::check_name(name) {
            return Answer::Unavailable(reason);
        }
        let mut place = Place::First;
        loop {
            let generated = match self.generate(config, place) {
                Ok(generated) => generated,
                Err(reason) => return Answer::Unavailable(reason),
            };
            let mut command = Command::new(&self.sources().program);
            command.arg("-F").arg(generated.file.path());
            command.args(options::fixed(version));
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
                    return Answer::Values(probe::values(&output));
                }
                Ok(Ended::Exited {
                    success: false,
                    messages,
                    ..
                }) => {
                    return Answer::Refused(probe::refusal(
                        &messages,
                        generated.file.path(),
                        &generated.origins,
                    ));
                }
                Ok(Ended::Stopped) => return Answer::Late,
                Err(error) => return Answer::Unavailable(format!("ssh did not start: {error}")),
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

    /// End what still runs. Nothing is started or written afterwards, so that
    /// the profile's registry can remove the ssh folder for good.
    pub(crate) fn close(&self) {
        self.0.closed.store(true, Ordering::Release);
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

/// A generated file and what each of its lines came from.
struct Generated {
    file: folder::Written,
    origins: Vec<Option<Origin>>,
}

#[cfg(test)]
pub(crate) mod tests;
