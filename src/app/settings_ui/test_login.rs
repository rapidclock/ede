//! **Test** on the page of a target: a login that only tells how it went.
//!
//! It has a connection of its own and logs in with the draft as it stands,
//! saved or not. When the login succeeds, the server is asked whether it runs
//! commands too, and then the connection ends.

use crate::{
    app::question::About,
    ssh::{
        Ssh,
        command::Allowed,
        connect::{Connection, Event, Login},
        options::Config,
        outcome::Outcome,
        probe::Refusal,
        secret::Owner,
    },
};
use std::{
    sync::mpsc::{Receiver, TryRecvError, channel},
    thread,
};

/// A test from its start until its result goes away.
pub(super) struct Test {
    owner: Owner,
    /// The settings that it is about.
    config: Config,
    stage: Stage,
}

enum Stage {
    LoggingIn(Connection),
    /// The login succeeded, which these lines say. The connection stays until
    /// it is known whether the server runs commands.
    Asking(Connection, Receiver<Allowed>, String),
    Done(Report),
}

/// How a test ended.
#[derive(Debug)]
struct Report {
    lines: Vec<String>,
    is_failure: bool,
}

/// What a test has for the rest of the program.
pub(super) enum News {
    /// Something to show in a dialog.
    Ask(About),
    /// `ssh` refused an option, which has a row of its own in Settings.
    Refused(Refusal),
}

impl std::fmt::Debug for Test {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Test")
            .field("owner", &self.owner)
            .field("lines", &self.lines())
            .finish_non_exhaustive()
    }
}

impl Report {
    fn of(outcome: &Outcome, name: &str) -> Self {
        Self {
            lines: outcome.lines(name),
            is_failure: *outcome != Outcome::Cancelled,
        }
    }
}

impl Test {
    /// Log in to `owner` with the settings of `config`.
    pub(super) fn start(ssh: &Ssh, owner: Owner, config: Config) -> Self {
        let connection = ssh.connect(Login {
            owner: owner.clone(),
            config: config.clone(),
            user: None,
            port: None,
            by_user: true,
        });
        let stage = match connection {
            Ok(connection) => Stage::LoggingIn(connection),
            Err(error) => Stage::Done(Report {
                lines: vec![format!("ssh could not be started: {error}")],
                is_failure: true,
            }),
        };
        Self {
            owner,
            config,
            stage,
        }
    }

    /// Whether this is still about `config`.
    pub(super) fn is_about(&self, config: &Config) -> bool {
        self.config == *config
    }

    pub(super) fn is_running(&self) -> bool {
        !matches!(self.stage, Stage::Done(_))
    }

    /// End it. The connection is ended on its own thread.
    pub(super) fn stop(&mut self) {
        if self.is_running() {
            self.stage = Stage::Done(Report::of(&Outcome::Cancelled, &self.owner.name));
        }
    }

    pub(super) fn is_failure(&self) -> bool {
        matches!(&self.stage, Stage::Done(report) if report.is_failure)
    }

    /// What the page shows of it.
    pub(super) fn lines(&self) -> Vec<String> {
        match &self.stage {
            Stage::Done(report) => report.lines.clone(),
            _ => vec![format!("Testing {}…", self.owner.name)],
        }
    }

    /// Take in what happened. Whether anything new is to be shown.
    pub(super) fn poll(&mut self, news: &mut Vec<News>) -> bool {
        let name = &self.owner.name;
        let next = match &self.stage {
            Stage::Done(_) => None,
            Stage::LoggingIn(connection) => loop {
                match connection.event() {
                    None => break None,
                    Some(Event::Asked(question)) => {
                        news.push(News::Ask(About::Question(question)));
                    }
                    Some(Event::LoggedIn { user, key_changed }) => {
                        break Some(Next::Ask(logged_in(name, &user, key_changed)));
                    }
                    Some(Event::Ended(outcome)) => {
                        match &outcome {
                            Outcome::ChangedKey(changed) => {
                                news.push(News::Ask(About::KeyChanged {
                                    name: name.clone(),
                                    changed: changed.clone(),
                                }));
                            }
                            Outcome::Options(refusal) => {
                                news.push(News::Refused(refusal.clone()));
                            }
                            _ => {}
                        }
                        break Some(Next::Report(Report::of(&outcome, name)));
                    }
                    Some(Event::Dropped(reason)) => {
                        break Some(Next::Report(dropped(name, None, &reason)));
                    }
                }
            },
            Stage::Asking(connection, answer, login) => {
                let reason = match connection.event() {
                    Some(Event::Dropped(reason)) => Some(reason),
                    Some(Event::Ended(_)) => Some("the connection ended".into()),
                    _ => None,
                };
                match (reason, answer.try_recv()) {
                    (Some(reason), _) => {
                        Some(Next::Report(dropped(name, Some(login.clone()), &reason)))
                    }
                    (None, Ok(allowed)) => {
                        Some(Next::Report(finished(name, login.clone(), allowed)))
                    }
                    (None, Err(TryRecvError::Disconnected)) => {
                        let allowed = Allowed::NoAnswer;
                        Some(Next::Report(finished(name, login.clone(), allowed)))
                    }
                    (None, Err(TryRecvError::Empty)) => None,
                }
            }
        };
        match next {
            None => return false,
            Some(Next::Report(report)) => self.stage = Stage::Done(report),
            Some(Next::Ask(login)) => {
                let stage = std::mem::replace(
                    &mut self.stage,
                    Stage::Done(Report {
                        lines: Vec::new(),
                        is_failure: false,
                    }),
                );
                if let Stage::LoggingIn(connection) = stage {
                    let answer = ask(&connection);
                    self.stage = Stage::Asking(connection, answer, login);
                }
            }
        }
        true
    }
}

/// What follows from an event.
enum Next {
    /// Ask whether the server runs commands. The line tells of the login.
    Ask(String),
    Report(Report),
}

fn logged_in(name: &str, user: &str, key_changed: bool) -> String {
    let user = crate::ssh::outcome::clean(user);
    let mut line = format!("Logged in to {name} as {user}.");
    if key_changed {
        line.push_str(" Warning: the server's key changed; your ssh options allow that.");
    }
    line
}

fn finished(name: &str, login: String, allowed: Allowed) -> Report {
    let mut lines = vec![login];
    if allowed == Allowed::NoAnswer {
        lines.push(format!("{name}: commands give no usable answer"));
    }
    lines.push(
        if allowed == Allowed::Yes {
            "Commands on the server: allowed."
        } else {
            "Commands on the server: not allowed (file transfer only). Folder search will read \
             files instead."
        }
        .into(),
    );
    Report {
        lines,
        is_failure: false,
    }
}

fn dropped(name: &str, login: Option<String>, reason: &str) -> Report {
    let mut lines: Vec<_> = login.into_iter().collect();
    lines.push(format!("Lost the connection to {name}:"));
    lines.push(format!("  {reason}"));
    Report {
        lines,
        is_failure: true,
    }
}

/// Ask on another thread whether the server runs commands. It ends with the
/// connection at the latest.
fn ask(connection: &Connection) -> Receiver<Allowed> {
    let commands = connection.commands();
    let (sender, answer) = channel();
    let thread = thread::Builder::new().name("ede-ssh-test".into());
    // Without a thread the channel is closed, which counts as no answer.
    let _ = thread.spawn(move || sender.send(commands.are_allowed()));
    answer
}
