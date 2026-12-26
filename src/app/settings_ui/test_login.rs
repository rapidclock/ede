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
    sync::mpsc::{Receiver, channel},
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
                    Some(Event::LoggedIn {
                        server: [user, ..],
                        key_changed,
                    }) => {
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
                        break Some(Next::Report(dropped(name, None, reason)));
                    }
                }
            },
            Stage::Asking(connection, answer, login) => {
                let reason = match connection.event() {
                    Some(Event::Dropped(reason)) => Some(reason),
                    Some(Event::Ended(_)) => Some("the connection ended"),
                    _ => None,
                };
                match (reason, answer.try_recv()) {
                    (Some(reason), _) => {
                        Some(Next::Report(dropped(name, Some(login.clone()), reason)))
                    }
                    (None, Ok(allowed)) => {
                        Some(Next::Report(finished(name, login.clone(), allowed)))
                    }
                    // Without an answer the connection is about to end.
                    (None, Err(_)) => None,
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
/// connection at the latest, and then without an answer.
fn ask(connection: &Connection) -> Receiver<Allowed> {
    let commands = connection.commands();
    let (sender, answer) = channel();
    let from_thread = sender.clone();
    let thread = thread::Builder::new().name("ede-ssh-test".into());
    let started = thread.spawn(move || {
        if let Some(allowed) = commands.are_allowed() {
            let _ = from_thread.send(allowed);
        }
    });
    if started.is_err() {
        let _ = sender.send(Allowed::NoAnswer);
    }
    answer
}

#[cfg(test)]
mod tests {
    //! Test as a user meets it: buttons are pressed, and the page and the
    //! dialogs are looked at.

    use super::super::{
        Button, Control, Draft,
        ssh::{
            Spot,
            tests::{Panel, SMALL_AREA, USUAL_AREA},
        },
    };
    use crate::{app::Modal, input::Input};
    use crate::{
        app::question::{About, Answer, Spot as Part},
        ssh::{
            ask::Class,
            connect::{
                self,
                tests::{PASSWORD, stand_in, target},
            },
            options::{Config, Scope, Target},
            outcome::ChangedKey,
            test_server::{self, Server},
            tests::Fixture,
        },
    };
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    use std::{fs, path::Path, time::Duration};

    const TEST: Control = Control::SettingsButton(Button::Test);
    const STOP: Control = Control::SettingsButton(Button::StopTest);

    impl Panel {
        /// Settings with these targets, on the page of the first.
        fn on(fixture: &Fixture, targets: impl Into<Vec<Target>>) -> Self {
            let mut panel = Self::new(Some(fixture.ssh()), "");
            panel.draft_mut().revision.ssh.targets = targets.into();
            panel.area = USUAL_AREA;
            panel.enter(Spot::Target(0));
            panel
        }

        fn draft_mut(&mut self) -> &mut Draft {
            self.app
                .settings_ui
                .as_deref_mut()
                .expect("Settings is open")
        }

        /// Press Test and wait for its end or for a question.
        fn test(&mut self) {
            self.click(TEST);
            self.until(|panel| !panel.is_testing() || panel.app.question().is_some());
        }

        fn is_testing(&self) -> bool {
            self.draft().ssh_test_button() == Some(Button::StopTest)
        }

        fn class(&self) -> Option<Class> {
            match &self.app.question()?.about {
                About::Question(question) => Some(question.class),
                About::KeyChanged { .. } => None,
            }
        }

        /// Answer the question on the screen, and wait for what comes next.
        fn answer(&mut self, answer: Answer) {
            let id = self.app.question().expect("a question").id;
            self.app.forget_click();
            self.click(Control::Question(Part::Button(answer)));
            self.until(|panel| match panel.app.question() {
                Some(dialog) => dialog.id != id,
                None => !panel.is_testing(),
            });
        }

        /// The lines of the page before its first heading.
        fn report(&mut self) -> Vec<String> {
            let mut page = self.page();
            let end = page.iter().position(|line| line.starts_with("Server"));
            page.truncate(end.expect("the heading of a target's page"));
            page
        }
    }

    /// Check C1: a login with a key, and what the page says of it.
    #[test]
    fn a_test_tells_who_logged_in_and_whether_commands_run() {
        let options = "Subsystem sftp internal-sftp\nForceCommand internal-sftp\n";
        for (options, commands) in [
            (
                "Subsystem sftp internal-sftp\n",
                &[" Commands on the server: allowed."][..],
            ),
            (
                options,
                &[
                    " Commands on the server: not allowed (file transfer",
                    " only). Folder search will read files instead.",
                ],
            ),
        ] {
            let (Some(fixture), Some(server)) = (Fixture::real(), Server::start(options)) else {
                return;
            };
            let known = fixture.root().join("known");
            server.make_known(&known, &server.host());
            let mut panel = Panel::on(&fixture, [server.target("web1", &known)]);
            assert_eq!(
                panel.footer(),
                "[Back] [Test]                                          [Save] [Discard] [Exit]"
            );
            panel.click(TEST);
            assert_eq!(panel.page()[0], " Testing web1…");
            assert!(
                panel.footer().starts_with("[Back] >Stop<"),
                "{}",
                panel.footer()
            );
            panel.until(|panel| !panel.is_testing());
            let user = test_server::user();
            let report = panel.report();
            assert_eq!(report[0], format!(" Logged in to web1 as {user}."));
            assert_eq!(report[1..], *commands);
            assert!(!panel.is_red("Logged in"));
            assert!(
                panel.footer().starts_with("[Back] >Test<"),
                "{}",
                panel.footer()
            );
            // The connection ends by itself.
            server.wait_until_idle();
            assert_eq!(server.logins(), 1);
            panel.app.ssh.as_ref().unwrap().close();
            assert_eq!(fixture.left(), 0);
        }
    }

    /// Check C2: a new server is asked about until the user accepts it.
    #[test]
    fn a_test_asks_about_a_new_server() {
        let (Some(fixture), Some(server)) = (Fixture::real(), Server::plain()) else {
            return;
        };
        let known = fixture.root().join("known");
        let mut panel = Panel::on(&fixture, [server.target("web1", &known)]);
        panel.test();
        assert_eq!(panel.class(), Some(Class::NewServer));
        let screen = panel.screen().join("\n");
        assert!(screen.contains("SSH: web1 · New server"), "{screen}");
        assert!(screen.contains("The authenticity of host"), "{screen}");
        panel.answer(Answer::Cancel);
        assert_eq!(panel.report(), [" Login to web1 cancelled"]);
        assert!(!panel.is_red("cancelled"));
        assert_eq!(panel.app.focus, Some(TEST));
        assert!(!known.exists());

        panel.test();
        panel.answer(Answer::Accept);
        assert!(panel.report()[0].starts_with(" Logged in to web1 as "));
        assert!(fs::read_to_string(&known).unwrap().contains(&server.host()));
        panel.test();
        assert_eq!(panel.class(), None);
        assert!(panel.report()[0].starts_with(" Logged in to web1 as "));

        let mut panel = Panel::on(&fixture, [server.target("web1", Path::new("/dev/null"))]);
        for _ in 0..2 {
            panel.test();
            assert_eq!(panel.class(), Some(Class::NewServer));
            panel.answer(Answer::Accept);
            assert!(panel.report()[0].starts_with(" Logged in to web1 as "));
        }
    }

    /// A target that was renamed or deleted has no page with Forget any more.
    #[test]
    fn a_target_that_is_gone_leaves_no_password() {
        let fixture = stand_in(&format!("ask \"{PASSWORD}\"\ngreet\nserve"));
        let mut panel = Panel::new(Some(fixture.ssh()), "[[ssh.targets]]\nname = \"web1\"\n");
        panel.enter(Spot::Target(0));
        panel.test();
        panel.answer(Answer::Ok);
        let owner = connect::tests::login("web1", Config::default()).owner;
        let remembers = |panel: &mut Panel| {
            panel.app.poll_settings(None);
            panel.app.ssh.as_ref().unwrap().vault().remembers(&owner)
        };
        assert!(remembers(&mut panel));
        // The change can still be discarded.
        panel.draft_mut().revision.ssh.targets[0].name = "web2".into();
        assert!(remembers(&mut panel));
        panel.app.settings_ui = None;
        assert!(remembers(&mut panel));
        panel.app.settings.applied.ssh.targets[0].name = "web2".into();
        assert!(!remembers(&mut panel));
    }

    /// Checks C4 and C5: a wrong and a right password, and Forget.
    #[test]
    fn a_remembered_password_can_be_forgotten() {
        let fixture = stand_in(&format!(
            "ask \"{PASSWORD}\"\nwhile [ \"$answer\" != right ]; do\n\
             other 'Permission denied, please try again.'\nask \"{PASSWORD}\"\ndone\ngreet\nserve"
        ));
        let mut panel = Panel::on(&fixture, [target("web1"), target("web2")]);
        let type_in = |panel: &mut Panel, text: &str| {
            assert_eq!(panel.class(), Some(Class::Password));
            for ch in text.chars() {
                panel.press(KeyCode::Char(ch));
            }
            panel.answer(Answer::Ok);
        };
        panel.test();
        type_in(&mut panel, "wrong");
        let screen = panel.screen().join("\n");
        assert!(
            screen.contains("  Permission denied, please try again."),
            "{screen}"
        );
        type_in(&mut panel, "right");
        let row = " Remembered until ede closes: password  [Forget]";
        let report = panel.report();
        assert_eq!(report[0], " Logged in to web1 as rt.");
        assert_eq!(report.last().unwrap(), row);
        panel.test();
        assert_eq!(panel.class(), None, "it is remembered");

        // It is about this target only.
        panel.click(Control::SettingsButton(Button::Back));
        panel.enter(Spot::Target(1));
        panel.until(|_| true);
        assert!(panel.report().is_empty());
        panel.click(Control::SettingsButton(Button::Back));
        panel.enter(Spot::Target(0));
        panel.until(|panel| panel.draft().ssh_spots().contains(&Spot::Forget));
        assert_eq!(panel.report(), [row], "the result went with the page");
        panel.area = SMALL_AREA;
        panel.enter(Spot::Forget);
        assert!(!panel.draft().ssh_spots().contains(&Spot::Forget));
        panel.area = USUAL_AREA;
        assert!(panel.report().is_empty());
        panel.test();
        assert_eq!(panel.class(), Some(Class::Password));
        panel.answer(Answer::Cancel);
        assert_eq!(panel.report(), [" Login to web1 cancelled"]);
    }

    /// Stop, leaving the page and a change of what is tested end a test, and
    /// its question with it.
    #[test]
    fn a_test_ends_with_what_it_is_about() {
        let fixture = stand_in(&format!("ask \"{PASSWORD}\"\nsleep 600"));
        let mut panel = Panel::on(&fixture, [target("web1")]);
        // A question is open and closes with the test.
        panel.test();
        assert!(panel.app.question().is_some());
        panel.draft_mut().revision.ssh.targets[0].host = Some("other".into());
        panel.until(|panel| panel.app.question().is_none());
        assert!(panel.report().is_empty());
        assert_eq!(panel.app.focus, Some(TEST));

        let slow = stand_in("sleep 600");
        let mut panel = Panel::on(&slow, [target("web1")]);
        panel.click(TEST);
        panel.app.forget_click();
        panel.click(STOP);
        assert_eq!(panel.report(), [" Login to web1 cancelled"]);
        assert_eq!(panel.app.focus, Some(TEST));
        panel.press(KeyCode::Enter);
        assert!(panel.is_testing());
        panel.click(Control::SettingsButton(Button::Back));
        panel.enter(Spot::Target(0));
        assert!(!panel.is_testing());
        assert!(panel.report().is_empty());

        // The second click of a double-click does not stop it, however slow
        // this machine is, and neither does a key that is still held.
        panel.app.forget_click();
        panel.app.click_interval = Duration::from_secs(3600);
        panel.click(TEST);
        panel.click(STOP);
        assert!(panel.is_testing());
        assert_eq!(panel.app.focus, Some(STOP));
        for code in [KeyCode::Enter, KeyCode::Char(' ')] {
            let kind = KeyEventKind::Repeat;
            let key = KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind);
            let layout = panel.layout();
            panel.app.input(Input::Key(key), &layout);
            assert!(panel.is_testing(), "{code:?}");
        }
        // Its line says all there is so far.
        panel.app.forget_click();
        panel.click(Control::SettingsSsh(Spot::Test));
        assert!(matches!(panel.app.modal, Some(Modal::Settings)));
        panel.app.settings_ui = None;
        for ssh in [&slow, &fixture] {
            ssh.ssh().close();
        }
        panel.app.ssh.as_ref().unwrap().close();
        assert_eq!(slow.left(), 0);
    }

    /// An option that `ssh` refuses is shown where a save shows it.
    #[test]
    fn a_refused_option_is_shown_under_its_row() {
        let Some(fixture) = Fixture::real() else {
            return;
        };
        let mut broken = target("web1");
        broken
            .options
            .add("Ciphers", "nonsense", Scope::Target)
            .unwrap();
        let mut panel = Panel::on(&fixture, [broken]);
        panel.test();
        let page = panel.page().join("\n");
        assert!(page.contains("Ciphers"), "{page}");
        assert!(page.contains("Bad SSH2 cipher spec"), "{page}");
        assert!(panel.is_red("Bad SSH2"));
        assert!(!panel.is_testing());
        assert_eq!(panel.app.focus, Some(panel.draft().focus()));
    }

    /// Check C7: the dialog, and a line on the page that stays.
    #[test]
    fn a_changed_key_is_shown_in_a_dialog() {
        let fixture = stand_in(
            "own 'debug1: Server host key: ssh-ed25519 SHA256:x'\n\
             own 'Offending ED25519 key in /k:3'\n\
             own 'Host key for h has changed and you have requested strict checking.'\n\
             own 'Host key verification failed.'\nexit 255",
        );
        let mut panel = Panel::on(&fixture, [target("web1")]);
        panel.click(TEST);
        panel.until(|panel| panel.app.question().is_some());
        let Some(About::KeyChanged { name, changed }) =
            panel.app.question().map(|dialog| &dialog.about)
        else {
            panic!("another dialog");
        };
        assert_eq!(name, "web1");
        assert_eq!(
            *changed,
            ChangedKey {
                host: "h".into(),
                command: Some("ssh-keygen -f '/k' -R 'h'".into()),
                offending: Some("Offending ED25519 key in /k:3".into()),
            }
        );
        assert!(
            panel
                .screen()
                .join("\n")
                .contains("SSH: web1 · Server key changed")
        );
        panel.press(KeyCode::Enter);
        assert_eq!(
            panel.report(),
            [
                " The key that identifies h is not the one ssh saved",
                " earlier, so ssh refused to connect."
            ]
        );
        assert!(panel.is_red("The key that identifies"));
        assert_eq!(panel.app.focus, Some(TEST));
    }

    /// Check C8: why a login failed, with the words of `ssh` under it. In a
    /// small window the start of it is on the page, and all of it in a window
    /// of its own.
    #[test]
    fn a_failure_is_readable_in_a_small_window() {
        let fixture = stand_in(
            "own 'ssh: connect to host web1.example.com port 22: Connection timed out'\nexit 255",
        );
        let mut panel = Panel::on(&fixture, [target("web1")]);
        panel.area = SMALL_AREA;
        panel.test();
        let screen = panel.screen();
        assert_eq!(
            screen[2].trim_matches('│').trim_end(),
            " Could not reach web1:"
        );
        assert_eq!(
            screen[3].trim_matches('│').trim_end(),
            "   ssh: connect to host"
        );
        assert!(panel.is_red("ssh: connect"));
        assert!(screen[4].contains(">Test<"), "{}", screen[4]);
        panel.enter(Spot::Test);
        let screen = panel.screen();
        let lines: Vec<_> = screen[1..5]
            .iter()
            .map(|line| line.trim_matches([' ', '─', '│', '┌', '┐']))
            .collect();
        assert_eq!(
            lines,
            [
                "Settings Details",
                "Could not reach web1:",
                "ssh: connect to host",
                "web1.example.com port 22:",
            ]
        );
        panel.press(KeyCode::Down);
        assert!(panel.screen().join("\n").contains("Connection timed out"));
        panel.press(KeyCode::Esc);
        assert_eq!(panel.app.focus, Some(Control::SettingsSsh(Spot::Test)));
        // The rows of the page can still be reached.
        panel.press(KeyCode::Down);
        assert_ne!(panel.draft().ssh_cursor(), Spot::Test);
        panel.screen();
    }

    /// The connection can end while ede tries whether there are commands.
    #[test]
    fn a_connection_that_ends_during_the_test_is_told() {
        // A greeting without a socket for commands.
        let fixture = stand_in("greeting\nserve");
        let mut panel = Panel::on(&fixture, [target("web1")]);
        panel.test();
        assert_eq!(
            panel.report(),
            [
                " Logged in to web1 as rt.",
                " Lost the connection to web1:",
                "   the connection ended",
            ]
        );
        assert!(panel.is_red("Lost the connection"));
    }

    /// A host of the ssh config can be tested too, and in a session that can
    /// not change settings.
    #[test]
    fn a_host_of_the_ssh_config_can_be_tested() {
        let fixture = stand_in("greet\nserve");
        fixture.user("Host web1\n  HostName h\n");
        let mut panel = Panel::new(Some(fixture.ssh()), "");
        panel.enter(Spot::Host(0));
        panel.test();
        let page = panel.page();
        assert_eq!(page[0], " Logged in to web1 as rt.");
        // The stand-in runs no commands.
        assert!(
            page[1].starts_with(" Commands on the server: not allowed"),
            "{page:?}"
        );
    }

    /// What a test found stays when the settings are saved.
    #[test]
    fn a_result_survives_a_save() {
        let fixture = stand_in("refuse");
        let mut panel = Panel::on(&fixture, [target("web1")]);
        panel.test();
        assert_eq!(panel.report()[0], " web1 refused the login:");
        panel.save();
        assert_eq!(panel.report()[0], ">web1 refused the login:");
        // Another option can change how it goes.
        panel.draft_mut().revision.ssh.targets[0].user = Some("rt".into());
        panel.until(|panel| !panel.draft().ssh_spots().contains(&Spot::Test));
        assert!(panel.report().is_empty());
    }
}
