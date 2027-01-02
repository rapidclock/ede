//! Two users of one server, as the dialogs and the editor are, and what
//! becomes of a connection that drops. Most of this has a clock that only the
//! test moves.

use super::{
    super::{
        address::Kind,
        ask::Class,
        connect::{
            Reply,
            tests::{PASSWORD, stand_in, target},
        },
        files::tests::Remote,
        test_server::{Server as Sshd, config, make_key},
        tests::Fixture,
    },
    *,
};
use crate::test_support::deadline;
use std::{fs, path::Path, thread, time::Duration, time::Instant};

const SECOND: Duration = Duration::from_secs(1);
const MINUTE: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(60 * 60);

impl Connections {
    /// Take in what happens until `is_done`.
    #[track_caller]
    pub(crate) fn until<T>(&self, what: &str, mut is_done: impl FnMut() -> Option<T>) -> T {
        let until = deadline();
        loop {
            self.poll();
            if let Some(done) = is_done() {
                return done;
            }
            assert!(Instant::now() < until, "{what}");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Move the time on. From now on it stands still in between.
    pub(crate) fn pass(&self, time: Duration) {
        self.move_on(time, time);
    }

    /// The computer sleeps for this long.
    pub(crate) fn sleep(&self, time: Duration) {
        self.move_on(Duration::ZERO, time);
    }

    fn move_on(&self, awake: Duration, passed: Duration) {
        let (now, day) = self.0.clock.now();
        *self.0.clock.stopped.lock().unwrap() = Some((now + awake, day + passed));
        self.poll();
    }

    fn now(&self) -> Instant {
        self.0.clock.now().0
    }

    /// What the user was told since the last time. No dialog asked anything.
    #[track_caller]
    pub(crate) fn told(&self) -> Vec<String> {
        let news = std::iter::from_fn(|| self.news());
        let told = news.map(|news| match news {
            News::Told(text) => text,
            other => panic!("{other:?}"),
        });
        told.collect()
    }
}

impl Hold {
    /// Log in and wait for the end of that.
    #[track_caller]
    pub(crate) fn logged_in(&self) -> Files {
        self.login();
        self.0.connections.until("no login", || match self.state() {
            State::LoggedIn(files, _) => Some(files),
            State::Down(down) => panic!("{down:?}"),
            State::New | State::LoggingIn | State::Away(_) => None,
        })
    }

    /// Wait until the connection is lost, and no try goes on.
    #[track_caller]
    pub(crate) fn away(&self) -> Away {
        let connections = &self.0.connections;
        connections.until("no end", || match self.state() {
            State::Away(Away::Reconnecting { next: None, .. }) => None,
            State::Away(away) => Some(away),
            _ => None,
        })
    }

    /// How long it is until the next try, once the last one has failed.
    #[track_caller]
    pub(crate) fn next_try(&self) -> Duration {
        match self.away() {
            Away::Reconnecting { next, .. } => next.unwrap(),
            other => panic!("{other:?}"),
        }
    }

    #[track_caller]
    pub(crate) fn down(&self) -> Arc<Down> {
        self.0
            .connections
            .until("still there", || match self.state() {
                State::Down(down) => Some(down),
                _ => None,
            })
    }
}

fn web1() -> Server {
    Server::picked("web1", Kind::Target)
}

/// C14: whoever uses a server shares its connection, and the last one ends
/// it.
#[test]
fn a_server_has_one_connection_until_nobody_needs_it() {
    let Some(remote) = Remote::new() else {
        return;
    };
    drop(remote.connection);
    remote.server.wait_until_idle();
    let before = remote.server.logins();
    let known = remote.fixture.home.join("known");
    let connections = Connections::new(remote.ssh);
    connections.configure(&config([remote.server.target("web1", &known)]));
    let (one, other) = (connections.hold(&web1()), connections.hold(&web1()));
    assert!(matches!(one.state(), State::New));
    let files = one.logged_in();
    assert!(files.is_same(&other.logged_in()));
    assert_eq!(remote.server.logins(), before + 1);
    let State::LoggedIn(_, account) = other.state() else {
        panic!("the other does not see it");
    };
    let user = super::super::test_server::user();
    let port = remote.server.port();
    assert_eq!(account.address, format!("{user}@127.0.0.1:{port}"));
    assert!(!account.key_changed);
    drop(one);
    assert!(files.home(&|| false).is_ok());
    drop(other);
    remote.server.wait_until_idle();
    assert!(files.home(&|| false).is_err());
    // The next one starts anew.
    let again = connections.hold(&web1());
    assert!(matches!(again.state(), State::New));
    assert!(!files.is_same(&again.logged_in()));
}

/// The same name with another user or port is another server.
#[test]
fn what_was_typed_tells_servers_apart() {
    let fixture = stand_in("greet; serve");
    let connections = Connections::new(fixture.ssh());
    connections.configure(&config([target("web1")]));
    let plain = connections.hold(&web1());
    let user = Server {
        user: Some("rt".into()),
        ..web1()
    };
    let port = Server {
        port: Some(22),
        ..web1()
    };
    let others = [connections.hold(&user), connections.hold(&port)];
    let files = plain.logged_in();
    for other in &others {
        assert!(matches!(other.state(), State::New));
        assert!(!other.logged_in().is_same(&files));
    }
}

/// C17: a name that was a target reaches nothing once the target is gone,
/// while the same name as one of a computer does.
#[test]
fn a_target_that_is_gone_starts_no_ssh() {
    let fixture = stand_in("touch \"$0.started\"; greet; serve");
    let connections = Connections::new(fixture.ssh());
    connections.configure(&config([target("web2")]));
    let hold = connections.hold(&web1());
    hold.login();
    assert_eq!(
        hold.down().line("web1"),
        "web1 is no longer a target in Settings > SSH. Add it again to connect, or close \
         this Session."
    );
    let started = fixture.root().join("ssh.started");
    assert!(!started.exists());
    // It was added again.
    connections.configure(&config([target("web1")]));
    let files = hold.logged_in();
    // A connection that is there stays.
    connections.configure(&config([]));
    assert!(files.is_same(&hold.files().unwrap()));
    drop(hold);
    std::fs::remove_file(&started).unwrap();
    connections
        .hold(&Server::picked("web1", Kind::Other))
        .logged_in();
    assert!(started.exists());
}

/// As long as the settings could not be read, each name could be that of a target. So
/// none reaches anything, whatever it was taken for.
#[test]
fn without_the_settings_no_name_starts_ssh() {
    let fixture = stand_in("touch \"$0.started\"; greet; serve");
    let started = fixture.root().join("ssh.started");
    for (unread, text) in [
        (
            Unread::Error,
            "config.toml has an error, so ede does not know its SSH targets. Correct it and \
             choose Reload in Settings.",
        ),
        (
            Unread::Skipped,
            "config.toml was not read, so ede does not know its SSH targets. Choose Reload in \
             Settings.",
        ),
    ] {
        let connections = Connections::new(fixture.ssh());
        assert_eq!(connections.kind("web1"), None);
        let kinds = [Kind::Target, Kind::Host, Kind::Other];
        let holds = kinds.map(|kind| connections.hold(&Server::picked("web1", kind)));
        holds[0].login();
        assert!(matches!(holds[0].state(), State::LoggingIn));
        connections.has_no_settings(unread);
        assert_eq!(connections.kind("web1"), Some(Kind::Other));
        for hold in &holds {
            hold.login();
            assert_eq!(hold.down().line("web1"), text);
            hold.reconnect();
            assert_eq!(hold.down().line("web1"), text);
        }
        assert!(!started.exists());

        connections.configure(&config([target("web1")]));
        assert_eq!(connections.kind("web1"), Some(Kind::Target));
        holds[0].logged_in();
        fs::remove_file(&started).unwrap();
    }
}

/// A target was taken out of the settings, and its name is one of a computer
/// too. Whoever comes first, only the one who means the computer gets it.
#[test]
fn a_target_that_is_gone_takes_no_connection_of_another() {
    let fixture = stand_in("greet; serve");
    let host = Server::picked("web1", Kind::Host);
    for target_first in [true, false] {
        let connections = Connections::new(fixture.ssh());
        connections.configure(&config([]));
        let hold = |server: &Server| {
            let hold = connections.hold(server);
            hold.login();
            hold
        };
        let (gone, there) = if target_first {
            (hold(&web1()), hold(&host))
        } else {
            let there = hold(&host);
            there.logged_in();
            (hold(&web1()), there)
        };
        there.logged_in();
        assert_eq!(*gone.down(), Down::Gone);
        assert!(gone != there);
        // Names that were never a target are one.
        assert!(there == connections.hold(&Server::picked("web1", Kind::Other)));
    }
}

#[test]
fn a_login_waits_for_the_settings() {
    let fixture = stand_in("greet; serve");
    let connections = Connections::new(fixture.ssh());
    let hold = connections.hold(&web1());
    hold.login();
    assert!(!connections.poll());
    assert!(matches!(hold.state(), State::LoggingIn));
    connections.configure(&config([target("web1")]));
    hold.logged_in();
}

/// Both threads see everything, and the questions go to the one that asks
/// for them.
#[test]
fn questions_and_ends_arrive() {
    let fixture = stand_in(&format!(
        "ask \"{PASSWORD}\"; [ \"$answer\" = right ] || refuse; greet; read stop; exit 1"
    ));
    let connections = Connections::new(fixture.ssh());
    connections.configure(&config([target("web1")]));
    let hold = connections.hold(&web1());
    for (answer, expected) in [
        (None, Some("Login to web1 cancelled")),
        (
            Some("wrong"),
            Some("web1 refused the login: rt@h: Permission denied (password)."),
        ),
        (Some("right"), None),
    ] {
        let before = connections.changes();
        hold.login();
        let news = connections.until("no question", || connections.news());
        assert!(connections.changes() > before);
        let News::Asked(mut question) = news else {
            panic!("{news:?}");
        };
        assert_eq!(question.class, Class::Password);
        match answer {
            Some(answer) => {
                let mut field = question.field.take().unwrap();
                assert!(field.push(answer));
                question.answer(Reply::Text(field, false));
            }
            None => {
                hold.cancel();
                connections.until("still asks", || (!question.is_open()).then_some(()));
            }
        }
        match expected {
            Some(expected) => assert_eq!(hold.down().line("web1"), expected),
            None => {
                hold.logged_in();
            }
        }
    }
    hold.files().unwrap().cut();
    assert!(hold.files().is_none());
    let news = connections.until("nothing is told", || connections.news());
    let News::Told(text) = news else {
        panic!("{news:?}");
    };
    assert_eq!(
        text,
        "Connection to web1 lost: the connection ended. Reconnecting…"
    );
    // It is not told twice.
    assert!(!connections.poll());
    assert!(connections.news().is_none());
}

/// A connection that drops, with a script in the place of `ssh` that does what
/// the test says.
struct Line {
    fixture: Fixture,
    connections: Connections,
    hold: Hold,
}

/// What the script does.
const THERE: &str = "greet; serve";
const GONE: &str = "own 'ssh: connect to host h port 22: Connection refused'; exit 255";
const SILENT: &str = "serve";

impl Line {
    fn new() -> Self {
        let fixture = stand_in("echo $$ >>\"$0.tries\"; . \"$0.does\"");
        let connections = Connections::new(fixture.ssh());
        connections.configure(&config([target("web1"), target("web2")]));
        let hold = connections.hold(&web1());
        Self {
            fixture,
            connections,
            hold,
        }
    }

    /// The connection is there, and time stands still.
    fn connected() -> Self {
        let line = Self::new();
        line.does(THERE);
        line.hold.logged_in();
        line.connections.pass(Duration::ZERO);
        line
    }

    /// The connection drops, and every try until now fails.
    fn lost() -> Self {
        let line = Self::connected();
        line.does(GONE);
        line.cut();
        line
    }

    fn does(&self, script: &str) {
        fs::write(self.fixture.root().join("ssh.does"), script).unwrap();
    }

    /// How often `ssh` was started.
    fn tries(&self) -> usize {
        self.processes().len()
    }

    fn processes(&self) -> Vec<String> {
        let tries = fs::read_to_string(self.fixture.root().join("ssh.tries")).unwrap();
        tries.lines().map(str::to_owned).collect()
    }

    fn cut(&self) {
        self.hold.files().unwrap().cut();
        self.hold.away();
    }

    /// Wait until `ssh` was started this often.
    fn until_tries(&self, tries: usize) {
        let what = format!("not {tries} tries");
        self.connections
            .until(&what, || (self.tries() == tries).then_some(()));
    }

    /// Nothing happens in this time.
    fn is_quiet_for(&self, time: Duration) {
        let tries = self.tries();
        for _ in 0..20 {
            self.connections.pass(time / 20);
            assert!(!self.is_trying());
        }
        assert_eq!(self.tries(), tries);
        assert_eq!(self.connections.told(), [""; 0]);
    }

    fn is_trying(&self) -> bool {
        matches!(
            self.hold.state(),
            State::Away(Away::Reconnecting { next: None, .. })
        )
    }

    /// Move the time on to each try until there is no other, and return their
    /// times in seconds. `then` follows each of them.
    fn tries_until_paused(&self, then: impl Fn(&Self)) -> Vec<u64> {
        let start = self.connections.now();
        let mut times = Vec::new();
        while let Away::Reconnecting { next, .. } = self.hold.away() {
            let next = next.unwrap();
            assert!(!next.is_zero());
            self.connections.pass(next - Duration::from_millis(1));
            assert!(!self.is_trying(), "too early");
            self.connections.pass(Duration::from_millis(1));
            times.push((self.connections.now() - start).as_secs());
            assert!(times.len() < 100, "it has no end: {times:?}");
            then(self);
        }
        times
    }
}

/// C2 and C5: ede tries at the agreed times, and stops after an hour.
#[test]
fn a_server_that_is_gone_is_tried_for_an_hour() {
    let line = Line::connected();
    line.does(GONE);
    line.cut();
    assert_eq!(
        line.connections.told(),
        ["Connection to web1 lost: the connection ended. Reconnecting…"]
    );
    let times = line.tries_until_paused(|_| {});
    let mut expected = vec![1, 3, 7, 15, 31];
    expected.extend((61..=600).step_by(30));
    expected.extend([1200, 1800, 2400, 3000, 3600]);
    assert_eq!(times, expected);
    assert_eq!(line.tries(), 1 + expected.len());
    assert_eq!(line.hold.away(), Away::Paused);
    assert_eq!(
        line.connections.told(),
        ["No connection to web1 for 1 hour. ede stopped trying; use Reconnect."]
    );
    line.is_quiet_for(10 * HOUR);
}

/// C2: a short interrupt ends by itself, and everybody hears of it once.
#[test]
fn a_connection_comes_back_by_itself() {
    let line = Line::lost();
    line.connections.told();
    line.connections.pass(SECOND);
    assert_eq!(line.hold.next_try(), 2 * SECOND);
    line.connections.pass(SECOND);
    let Away::Reconnecting { lost, next } = line.hold.away() else {
        panic!();
    };
    assert_eq!((lost, next), (2 * SECOND, Some(SECOND)));
    line.does(THERE);
    line.connections.pass(SECOND);
    let files = line.hold.logged_in();
    assert_eq!(line.connections.told(), ["Reconnected to web1 after 3 s"]);
    assert_eq!(line.tries(), 3);
    line.is_quiet_for(HOUR);
    assert!(files.is_same(&line.hold.files().unwrap()));
    // The next one is another drop, with its own times.
    line.does(GONE);
    line.cut();
    assert_eq!(line.hold.next_try(), SECOND);
}

/// C2: before each try `ssh` tells ede its options. It can look up a name for that, or run
/// a program of the user's config, which takes too long or fails while the network is away.
/// The tries go on, also after one that the user asked for.
#[test]
fn a_failed_question_for_the_options_ends_no_tries() {
    let line = Line::lost();
    line.connections.told();
    let options = line.fixture.root().join("ssh.options");
    let fails = |script: &str| {
        fs::write(&options, script).unwrap();
        line.connections.pass(line.hold.next_try());
        assert!(!line.hold.next_try().is_zero());
        assert_eq!(line.connections.told(), [""; 0]);
    };
    fails("exec sleep 60");
    fails("echo 'ssh: Could not resolve host \"web1\"' >&2; exit 255");
    line.hold.reconnect();
    assert_eq!(line.hold.next_try(), SECOND);
    assert_eq!(
        line.connections.told(),
        ["Could not reach web1: Could not resolve host \"web1\""]
    );
    fs::remove_file(&options).unwrap();
    line.does(THERE);
    line.connections.pass(SECOND);
    line.hold.logged_in();
}

/// C5: every sign that the user or the computer is back makes one try at once,
/// and the times begin anew.
#[test]
fn each_cause_begins_a_try_and_starts_over() {
    type Happens = fn(&Line);
    let causes: [(&str, Happens); 5] = [
        ("wake", |line| line.connections.sleep(HOUR)),
        ("session", |line| line.hold.restart(Cause::Session)),
        ("save", |line| line.hold.restart(Cause::Save)),
        ("typing", |line| line.hold.restart(Cause::Typing)),
        ("reconnect", |line| line.hold.reconnect()),
    ];
    let line = Line::lost();
    for is_paused in [false, true] {
        for (cause, happens) in causes {
            if is_paused {
                line.tries_until_paused(|_| {});
                assert_eq!(line.hold.away(), Away::Paused);
            } else {
                // Not one that is held back.
                line.connections.pass(MINUTE);
                for _ in 0..4 {
                    line.connections.pass(line.hold.next_try());
                }
                assert!(line.hold.next_try() > 2 * SECOND);
            }
            let tries = line.tries();
            happens(&line);
            assert!(line.is_trying(), "{cause} {is_paused}");
            assert_eq!(line.hold.next_try(), SECOND, "{cause} {is_paused}");
            assert_eq!(line.tries(), tries + 1, "{cause} {is_paused}");
        }
    }
}

/// C5: two causes that come together make one try.
#[test]
fn causes_that_come_together_make_one_try() {
    let line = Line::lost();
    line.connections.pass(MINUTE);
    line.hold.away();
    let tries = line.tries();
    line.hold.restart(Cause::Session);
    line.hold.away();
    for cause in [Cause::Save, Cause::Typing] {
        line.hold.restart(cause);
        assert!(!line.is_trying());
    }
    assert_eq!(line.tries(), tries + 1);
    // The user's own wish is never held back.
    line.hold.reconnect();
    line.hold.away();
    assert_eq!(line.tries(), tries + 2);
}

/// C5: while a try goes on nothing begins another, but Reconnect does, as it
/// can ask the user.
#[test]
fn a_try_that_goes_on_is_the_one() {
    let line = Line::lost();
    line.does(SILENT);
    line.connections.pass(SECOND);
    line.until_tries(2);
    line.connections.pass(MINUTE);
    for cause in [Cause::Session, Cause::Save, Cause::Typing] {
        line.hold.restart(cause);
    }
    line.connections.sleep(HOUR);
    line.connections.told();
    assert!(line.is_trying());
    assert_eq!(line.tries(), 2);

    line.does(&format!("ask \"{PASSWORD}\"; {THERE}"));
    line.hold.reconnect();
    let news = line
        .connections
        .until("no question", || line.connections.news());
    let News::Asked(mut question) = news else {
        panic!("{news:?}");
    };
    let processes = line.processes();
    assert_eq!(processes.len(), 3);
    until_it_ends(&processes[1]);
    // Another press changes nothing.
    line.hold.reconnect();
    assert!(question.is_open());
    let mut field = question.field.take().unwrap();
    assert!(field.push("x"));
    question.answer(Reply::Text(field, false));
    line.hold.logged_in();
    assert_eq!(line.tries(), 3);
}

/// Wait until this process is not there any more.
fn until_it_ends(process: &str) {
    let until = deadline();
    let process = nix::unistd::Pid::from_raw(process.parse().unwrap());
    while nix::sys::signal::kill(process, None).is_ok() {
        assert!(Instant::now() < until, "{process} still runs");
        thread::sleep(Duration::from_millis(1));
    }
}

/// C5: a server that lets ede in and cuts the connection each time is asked no
/// more often than one that is gone.
#[test]
fn a_connection_that_does_not_hold_follows_the_schedule() {
    let line = Line::lost();
    line.does(THERE);
    let times = line.tries_until_paused(|line| {
        line.hold.logged_in();
        line.connections.pass(2 * SECOND);
        // Everybody who is there saves, and that changes nothing.
        line.hold.restart(Cause::Save);
        line.cut();
    });
    let mut expected = vec![1, 5, 11, 21, 39];
    expected.extend((71..=600).step_by(32));
    expected.extend([1200, 1800, 2400, 3000, 3600]);
    assert_eq!(times, expected);
    assert_eq!(line.hold.away(), Away::Paused);
    let told = line.connections.told();
    let paused = "No connection to web1 for 1 hour. ede stopped trying; use Reconnect.";
    assert_eq!(told.last().unwrap(), paused);
    assert_eq!(told.iter().filter(|text| *text == paused).count(), 1);
    line.is_quiet_for(HOUR);
}

/// A connection that stays for a minute is as good as any.
#[test]
fn a_connection_that_holds_ends_the_schedule() {
    let line = Line::lost();
    for _ in 0..3 {
        line.connections.pass(line.hold.next_try());
    }
    assert_eq!(line.hold.next_try(), 8 * SECOND);
    line.does(THERE);
    line.connections.pass(8 * SECOND);
    line.hold.logged_in();
    line.connections.pass(MINUTE - SECOND);
    line.does(GONE);
    line.cut();
    assert_eq!(line.hold.next_try(), 16 * SECOND);
    line.does(THERE);
    line.connections.pass(16 * SECOND);
    line.hold.logged_in();
    line.connections.pass(MINUTE);
    line.does(GONE);
    line.cut();
    assert_eq!(line.hold.next_try(), SECOND);
}

/// C5: ede would get the same answer again.
#[test]
fn an_answer_that_ede_does_not_understand_ends_the_tries() {
    let nonsense = r"greet; head -c 10 >&2; printf '\0\4\260\0'; serve";
    for is_first in [true, false] {
        let line = if is_first { Line::new() } else { Line::lost() };
        line.does(nonsense);
        let files = if is_first {
            line.hold.logged_in()
        } else {
            line.connections.pass(SECOND);
            line.hold.logged_in()
        };
        line.connections.pass(Duration::ZERO);
        line.connections.told();
        let tries = line.tries();
        assert!(files.look(Path::new("/x"), &|| false).is_err());
        let reason = "the server sent an answer ede does not understand";
        assert_eq!(line.hold.away(), Away::NeedsUser(reason.into()));
        assert_eq!(
            line.connections.told(),
            [format!("web1 needs you: {reason}. Use Reconnect.")]
        );
        line.is_quiet_for(2 * HOUR);
        assert_eq!(line.tries(), tries);
        for cause in [Cause::Session, Cause::Save, Cause::Typing] {
            line.hold.restart(cause);
        }
        line.connections.sleep(HOUR);
        assert_eq!(line.tries(), tries);
        line.does(THERE);
        line.hold.reconnect();
        line.hold.logged_in();
    }
}

/// C6: what only the user can do ends the tries at once, with its reason. ede
/// asks nothing. Then Reconnect asks.
#[test]
fn a_login_that_needs_the_user_waits_for_the_user() {
    let refused = "rt@h: Permission denied (publickey).";
    for (does, reason, asks) in [
        (
            format!("ask \"{PASSWORD}\"; {THERE}"),
            "the server asks for a password",
            true,
        ),
        (
            format!("ask \"Enter passphrase for key '/k': \"; {THERE}"),
            "the key needs its passphrase",
            true,
        ),
        (
            format!("ask \"The authenticity of host 'h' can't be established.\"; {THERE}"),
            "ssh does not know the server yet",
            true,
        ),
        (
            format!("own '{refused}'; exit 255"),
            "the server refused the login",
            false,
        ),
    ] {
        let line = Line::lost();
        line.does(&does);
        line.connections.told();
        line.connections.pass(SECOND);
        assert_eq!(line.hold.away(), Away::NeedsUser(reason.into()));
        assert_eq!(
            line.connections.told(),
            [format!("web1 needs you: {reason}. Use Reconnect.")]
        );
        line.is_quiet_for(2 * HOUR);
        line.connections.sleep(HOUR);
        for cause in [Cause::Session, Cause::Save, Cause::Typing] {
            line.hold.restart(cause);
        }
        assert_eq!(line.tries(), 2);

        line.hold.reconnect();
        let news = line
            .connections
            .until("no news", || line.connections.news());
        match news {
            News::Asked(question) => {
                assert!(asks);
                question.answer(Reply::Cancel);
                assert_eq!(
                    line.hold.away(),
                    Away::NeedsUser("the login was cancelled".into())
                );
                assert_eq!(line.connections.told(), ["Login to web1 cancelled"]);
            }
            News::Told(text) => {
                assert!(!asks);
                assert_eq!(text, format!("web1 refused the login: {refused}"));
                assert_eq!(line.hold.away(), Away::NeedsUser(reason.into()));
                assert_eq!(line.connections.told(), [""; 0]);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(line.tries(), 3);
    }
}

/// C6 with a real server, which changes while ede is away.
#[test]
fn a_real_server_that_changed_needs_the_user() {
    let (Some(remote), Some(jump)) = (Remote::new(), Sshd::plain()) else {
        return;
    };
    drop(remote.connection);
    let server = &remote.server;
    let home = &remote.fixture.home;
    let (known, known_jump) = (home.join("known"), home.join("known_jump"));
    jump.make_known(&known_jump, &jump.host());
    let mut web1 = server.target("web1", &known);
    let mut behind = web1.clone();
    behind.name = "web2".into();
    let mut middle = jump.target("jump", &known_jump);
    for (target, key, value) in [
        (&mut web1, "PreferredAuthentications", "publickey"),
        (&mut behind, "ProxyJump", "jump"),
        (&mut middle, "PreferredAuthentications", "publickey"),
    ] {
        let scope = super::super::options::Scope::Target;
        target.options.add(key, value, scope).unwrap();
    }
    let targets = [web1, behind, middle];
    let web2 = Server::picked("web2", Kind::Target);
    let locked = server.path("locked");
    make_key(&locked, "open sesame");

    let connections = Connections::new(remote.ssh.clone());
    let check = |to: &Server, reason: &str, change: &dyn Fn()| {
        connections.configure(&config(targets.clone()));
        connections.pass(Duration::ZERO);
        let hold = connections.hold(to);
        hold.logged_in();
        connections.told();
        change();
        for server in [server, &jump] {
            server.stop_connections();
        }
        hold.away();
        connections.told();
        connections.pass(SECOND);
        let name = &to.name;
        assert_eq!(hold.away(), Away::NeedsUser(reason.into()));
        let told = connections.told();
        assert_eq!(
            told,
            [format!("{name} needs you: {reason}. Use Reconnect.")]
        );
        connections.pass(HOUR);
        hold.reconnect();
        let news = connections.until("no news", || connections.news());
        // The passphrase is asked for, and the rest is told with all it has.
        if let News::Asked(question) = news {
            assert_eq!(question.class, Class::Passphrase);
            question.answer(Reply::Cancel);
        }
        hold.away();
        while connections.news().is_some() {}
    };
    let (accepted, key) = (server.path("accepted"), server.path("key"));
    let accepts = fs::read(&accepted).unwrap();
    let private = fs::read(&key).unwrap();
    check(&self::web1(), "the server refused the login", &|| {
        fs::write(&accepted, "").unwrap();
    });
    fs::write(&accepted, &accepts).unwrap();
    check(&self::web1(), "the key needs its passphrase", &|| {
        fs::copy(server.path("locked.pub"), &accepted).unwrap();
        fs::copy(&locked, &key).unwrap();
        fs::remove_file(server.path("key.pub")).unwrap();
    });
    fs::write(&accepted, &accepts).unwrap();
    fs::write(&key, private).unwrap();
    check(
        &self::web1(),
        "web1 is no longer a target in Settings > SSH",
        &|| connections.configure(&config([])),
    );
    let refuses = jump.path("accepted");
    let accepts = fs::read(&refuses).unwrap();
    check(&web2, "ssh could not log in on the way", &|| {
        fs::write(&refuses, "").unwrap();
    });
    fs::write(&refuses, accepts).unwrap();
    check(&web2, "ssh did not trust a host on the way", &|| {
        jump.replace_host_key();
    });
    check(&self::web1(), "the server's key changed", &|| {
        server.replace_host_key();
    });
}

/// C7: a password that ede still knows logs in without a word. One that the
/// server refuses is forgotten.
#[test]
fn a_remembered_password_brings_the_connection_back() {
    let line = Line::new();
    let asks =
        |right: &str| format!("ask \"{PASSWORD}\"; [ \"$answer\" = {right} ] || refuse; {THERE}");
    let answer = |text: &str| {
        let news = line
            .connections
            .until("no question", || line.connections.news());
        let News::Asked(mut question) = news else {
            panic!("{news:?}");
        };
        let mut field = question.field.take().unwrap();
        assert!(field.push(text));
        question.answer(Reply::Text(field, true));
        line.hold.logged_in();
    };
    let owner = Owner {
        name: "web1".into(),
        is_target: true,
    };
    let ssh = &line.connections.0.ssh;
    line.does(&asks("right"));
    line.connections.pass(Duration::ZERO);
    line.hold.login();
    answer("right");
    assert!(ssh.vault().remembers(&owner));
    line.cut();
    line.connections.pass(SECOND);
    line.hold.logged_in();
    assert_eq!(line.connections.told().len(), 2);

    // Somebody changed it on the server.
    line.does(&asks("other"));
    line.cut();
    line.connections.told();
    line.connections.pass(line.hold.next_try());
    let Away::NeedsUser(reason) = line.hold.away() else {
        panic!();
    };
    assert_eq!(&*reason, "the server refused the login");
    assert!(!ssh.vault().remembers(&owner));
    line.connections.told();
    line.hold.reconnect();
    answer("other");
    assert!(ssh.vault().remembers(&owner));

    // C11: Disconnect ends `ssh`, forgets the password, and nothing but
    // Reconnect brings the connection back.
    line.connections.told();
    line.hold.disconnect();
    assert_eq!(line.hold.away(), Away::Disconnected);
    assert_eq!(line.connections.told(), ["Disconnected from web1"]);
    assert!(!ssh.vault().remembers(&owner));
    until_it_ends(line.processes().last().unwrap());
    line.is_quiet_for(2 * MINUTE);
    for cause in [Cause::Session, Cause::Save, Cause::Typing] {
        line.hold.restart(cause);
    }
    line.connections.sleep(HOUR);
    line.hold.login();
    line.is_quiet_for(2 * HOUR);
    line.hold.reconnect();
    answer("other");
    assert_eq!(line.connections.told(), ["Reconnected to web1"]);
}

/// C11: also a login that goes on, and one that waits for its time.
#[test]
fn disconnect_ends_the_tries() {
    for is_trying in [false, true] {
        let line = Line::lost();
        line.does(SILENT);
        if is_trying {
            line.connections.pass(SECOND);
            line.until_tries(2);
        }
        line.connections.told();
        line.hold.disconnect();
        // Twice is once.
        line.hold.disconnect();
        assert_eq!(line.hold.away(), Away::Disconnected);
        assert_eq!(line.connections.told(), ["Disconnected from web1"]);
        if is_trying {
            until_it_ends(&line.processes()[1]);
        }
        line.is_quiet_for(2 * HOUR);
        // Now the server is gone for a while.
        line.does(GONE);
        line.hold.reconnect();
        assert_eq!(line.hold.next_try(), SECOND);
        line.does(THERE);
        line.connections.pass(SECOND);
        line.hold.logged_in();
    }
    // What was never connected has nothing to end.
    let line = Line::new();
    line.does(GONE);
    line.hold.disconnect();
    assert!(matches!(line.hold.state(), State::New));
    line.hold.login();
    line.hold.down();
    line.hold.disconnect();
    assert!(matches!(line.hold.state(), State::Down(_)));
    assert_eq!(line.connections.told(), [""; 0]);
}

/// A server that was never reached is not tried again.
#[test]
fn a_first_login_that_fails_is_not_repeated() {
    let line = Line::new();
    line.does(GONE);
    line.connections.pass(Duration::ZERO);
    line.hold.login();
    line.hold.down();
    line.is_quiet_for(2 * HOUR);
    line.connections.sleep(HOUR);
    for cause in [Cause::Session, Cause::Save, Cause::Typing] {
        line.hold.restart(cause);
    }
    assert_eq!(line.tries(), 1);
    assert!(line.connections.away(&web1()).is_none());
    line.does(THERE);
    line.hold.reconnect();
    line.hold.logged_in();
    assert_eq!(line.connections.told(), [""; 0]);
}

/// C12: after a sleep ede asks a server at once whether it is still there.
#[test]
fn a_connection_is_checked_when_the_computer_wakes() {
    let Some(remote) = Remote::with_home("echo $$ >../served") else {
        return;
    };
    drop(remote.connection);
    remote.server.wait_until_idle();
    let known = remote.fixture.home.join("known");
    let connections = Connections::new(remote.ssh.clone());
    let mut settings = config([remote.server.target("web1", &known)]);
    settings.drop_after = 60;
    connections.configure(&settings);
    let hold = connections.hold(&web1());
    let files = hold.logged_in();
    connections.sleep(HOUR);
    thread::sleep(Duration::from_millis(100));
    connections.poll();
    assert!(files.is_same(&hold.files().unwrap()), "it answers");
    remote.server.freeze();
    connections.sleep(HOUR);
    let start = Instant::now();
    connections.until("nothing noticed", || hold.files().is_none().then_some(()));
    let took = start.elapsed();
    assert!((9..=11).contains(&took.as_secs()), "{took:?}");
    connections.until("not told", || {
        (!connections.told().is_empty()).then_some(())
    });
    remote.server.come_back();
    connections.pass(SECOND);
    hold.logged_in();
}

/// C3 and C4: how long a silent server is waited for comes from the settings:
/// its own value, else what an ssh config says, else the general one.
#[test]
fn a_silent_server_is_noticed_after_the_time_of_the_settings() {
    let Some(remote) = Remote::new() else {
        return;
    };
    drop(remote.connection);
    let server = &remote.server;
    server.wait_until_idle();
    let home = &remote.fixture.home;
    let known = home.join("known");
    remote.fixture.user(&format!(
        "Host web3\n HostName 127.0.0.1\n Port {}\n IdentityFile {}\n IdentityAgent none\n \
         IdentitiesOnly yes\n UserKnownHostsFile {}\n ServerAliveInterval 2\n \
         ServerAliveCountMax 2\n",
        server.port(),
        server.key(),
        known.display(),
    ));
    let settings = |general: u64, own: Option<u64>| {
        let mut target = server.target("web1", &known);
        target.drop_after = own;
        let mut settings = config([target]);
        settings.drop_after = general;
        settings
    };
    let host = Server::picked("web3", Kind::Host);
    // Each with connections of its own, so that all of them wait at once.
    let all: Vec<_> = [
        ("general", settings(12, None), web1(), 11..=16),
        ("own", settings(30, Some(6)), web1(), 5..=9),
        ("ssh config", settings(30, None), host, 4..=7),
        ("changed", settings(6, None), web1(), 5..=9),
    ]
    .into_iter()
    .map(|(what, settings, server, expected)| {
        let connections = Connections::new(remote.ssh.clone());
        connections.configure(&settings);
        let hold = connections.hold(&server);
        hold.logged_in();
        (what, connections, hold, expected, None)
    })
    .collect();
    let mut all = all;
    // A value of the settings counts from the next login on.
    let changed = &all[3];
    changed.1.configure(&settings(60, None));
    server.freeze();
    let start = Instant::now();
    let until = deadline();
    while all.iter().any(|(.., noticed)| noticed.is_none()) {
        for (what, connections, hold, _, noticed) in &mut all {
            connections.poll();
            if noticed.is_none() && connections.away(hold.server()).is_some() {
                *noticed = Some(start.elapsed());
                let told = connections.told().concat();
                assert!(
                    told.contains("lost: the server stopped answering"),
                    "{what}: {told}"
                );
            }
        }
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(5));
    }
    for (what, _, _, expected, noticed) in &all {
        let noticed = noticed.unwrap();
        // A second that has begun does not count.
        assert!(expected.contains(&noticed.as_secs()), "{what}: {noticed:?}");
    }
    server.come_back();
    let (_, connections, hold, ..) = &all[3];
    hold.logged_in();
    // Now it is the new one.
    server.freeze();
    let start = Instant::now();
    while start.elapsed() < 10 * SECOND {
        connections.poll();
        assert!(hold.files().is_some());
        thread::sleep(Duration::from_millis(20));
    }
    server.come_back();
}

/// The time asleep counts in what the user reads.
#[test]
fn a_sleep_is_part_of_the_time_without_a_connection() {
    let line = Line::lost();
    line.does(SILENT);
    line.connections.pass(SECOND);
    line.connections.sleep(5 * MINUTE);
    let State::Away(away) = line.hold.state() else {
        panic!();
    };
    assert_eq!(away.text(), "lost 5 min ago · trying now");
}

/// C13: everybody who uses a server sees the same, and another server and
/// another Instance see nothing of it.
#[test]
fn a_drop_is_the_same_for_everybody() {
    let line = Line::connected();
    let same = line.connections.hold(&web1());
    let other = line.connections.hold(&Server::picked("web2", Kind::Target));
    other.logged_in();
    let second = Connections::new(line.fixture.ssh());
    second.configure(&config([target("web1")]));
    let far = second.hold(&web1());
    let files = far.logged_in();
    line.does(GONE);
    line.cut();
    let is_same = |state: State| match (state, line.hold.state()) {
        (State::Away(one), State::Away(other)) => one == other,
        _ => false,
    };
    assert!(is_same(same.state()));
    same.disconnect();
    assert!(is_same(same.state()));
    assert_eq!(line.connections.away(&web1()), Some(Away::Disconnected));
    second.poll();
    assert!(other.files().is_some());
    assert!(files.is_same(&far.files().unwrap()));
    assert_eq!(second.told(), [""; 0]);
}

/// The last one who needs a server takes its tries along.
#[test]
fn nobody_is_reached_for_nobody() {
    let line = Line::lost();
    let Line {
        fixture,
        connections,
        hold,
    } = line;
    drop(hold);
    connections.pass(HOUR);
    let tries = fs::read_to_string(fixture.root().join("ssh.tries")).unwrap();
    assert_eq!(tries.lines().count(), 1);
    assert!(connections.away(&web1()).is_none());
}

/// C15: every state has its word and its line.
#[test]
fn a_state_is_told_in_a_few_words() {
    let reconnecting = |lost: u64, next: Option<u64>| Away::Reconnecting {
        lost: Duration::from_millis(lost),
        next: next.map(Duration::from_millis),
    };
    for (away, word, text, waits) in [
        (
            reconnecting(42_900, Some(8000)),
            "reconnecting",
            "lost 42 s ago · next try in 8 s",
            "Save of a waits for web1",
        ),
        (
            // The second that has begun counts.
            reconnecting(60_000, Some(7001)),
            "reconnecting",
            "lost 1 min ago · next try in 8 s",
            "Save of a waits for web1",
        ),
        (
            reconnecting(3_599_999, Some(599_500)),
            "reconnecting",
            "lost 59 min ago · next try in 10 min",
            "Save of a waits for web1",
        ),
        (
            reconnecting(0, None),
            "reconnecting",
            "lost 0 s ago · trying now",
            "Save of a waits for web1",
        ),
        (
            Away::Paused,
            "paused",
            "no connection for 1 hour",
            "Save of a waits for web1. Use Reconnect.",
        ),
        (
            Away::NeedsUser("the server's key changed".into()),
            "needs you",
            "the server's key changed",
            "Save of a waits for web1. Use Reconnect.",
        ),
        (
            Away::Disconnected,
            "disconnected",
            "disconnected by you",
            "Save of a waits for web1. Use Reconnect.",
        ),
    ] {
        assert_eq!(away.word(), word);
        assert_eq!(away.text(), text);
        assert_eq!(away.holds_up("a", "web1"), waits);
        let waits = if away.rests() {
            "Waiting for web1. Use Reconnect."
        } else {
            "Waiting for web1…"
        };
        assert_eq!(away.waits("web1"), waits);
    }
}

/// A connection that came back just before the computer slept, and is gone when
/// it wakes: that is a new drop, whose tries begin anew.
#[test]
fn a_sleep_soon_after_a_reconnect_starts_over() {
    let line = Line::lost();
    let start = line.connections.now();
    while line.connections.now() - start < 20 * MINUTE {
        line.connections.pass(line.hold.next_try());
        line.hold.away();
    }
    line.does(THERE);
    line.connections.pass(line.hold.next_try());
    line.hold.logged_in();
    line.connections.pass(30 * SECOND);
    line.connections.told();
    line.connections.sleep(8 * HOUR);
    line.does(GONE);
    line.cut();
    assert_eq!(line.hold.next_try(), SECOND);
    assert_eq!(
        line.connections.told(),
        ["Connection to web1 lost: the connection ended. Reconnecting…"]
    );
}

/// Whoever closes a dialog that waits for a login wants none any more. Then all
/// is as it was before, and no question comes later.
#[test]
fn a_login_of_a_dialog_ends_with_it() {
    let line = Line::connected();
    line.does(GONE);
    line.cut();
    // ede went on by itself, and does so again.
    let slow = format!("sleep 0.2; ask \"{PASSWORD}\"; {THERE}");
    line.does(SILENT);
    let asked = line.hold.ask();
    line.until_tries(2);
    let process = line.processes().pop().unwrap();
    drop(asked);
    until_it_ends(&process);
    assert_eq!(line.hold.next_try(), SECOND);

    // Only the user can go on, and has not done so.
    line.does(&slow);
    line.connections.pass(SECOND);
    let needs = Away::NeedsUser("the server asks for a password".into());
    assert_eq!(line.hold.away(), needs);
    let is_as_before = |before: &Away| {
        let tries = line.tries();
        line.connections.told();
        drop(line.hold.ask());
        assert_eq!(line.hold.away(), *before);
        thread::sleep(Duration::from_millis(400));
        line.is_quiet_for(HOUR);
        assert!(line.connections.news().is_none());
        assert!(line.tries() <= tries + 1);
    };
    is_as_before(&needs);
    line.hold.disconnect();
    is_as_before(&Away::Disconnected);
    // The same when the server can not be reached, and the dialog waits on.
    line.does(GONE);
    for is_trying in [false, true] {
        let asked = line.hold.ask();
        let next = line.hold.next_try();
        line.does(SILENT);
        if is_trying {
            line.connections.pass(next);
            assert!(line.is_trying());
        }
        drop(asked);
        assert_eq!(line.hold.away(), Away::Disconnected);
        line.connections.told();
        line.is_quiet_for(HOUR);
        line.does(GONE);
    }

    // Somebody else came to it.
    line.does(&format!("sleep 0.2; {THERE}"));
    let asked = line.hold.ask();
    line.hold.reconnect();
    drop(asked);
    line.hold.logged_in();
}

/// The same for the first login. One that others wait for goes on.
#[test]
fn a_first_login_of_a_dialog_ends_with_it() {
    let line = Line::new();
    line.does(&format!("sleep 0.2; {THERE}"));
    drop(line.hold.ask());
    assert!(matches!(line.hold.state(), State::New));
    let asked = line.hold.ask();
    line.hold.login();
    drop(asked);
    line.hold.logged_in();
}

/// Enter once more in the same dialog begins no other login, and the login still
/// ends with the dialog.
#[test]
fn a_dialog_that_asks_twice_has_one_login() {
    let line = Line::connected();
    line.hold.disconnect();
    line.does(SILENT);
    let mut asked = line.hold.ask();
    line.until_tries(2);
    for _ in 0..3 {
        asked = line.hold.ask();
    }
    assert_eq!(line.tries(), 2);
    assert!(line.is_trying());
    drop(asked);
    assert_eq!(line.hold.away(), Away::Disconnected);
    // When the first one has failed there is another one, and it ends in the
    // same way.
    line.does(GONE);
    let first = line.hold.ask();
    line.hold.next_try();
    line.does(SILENT);
    let tries = line.tries();
    let second = line.hold.ask();
    drop(first);
    line.until_tries(tries + 1);
    assert!(line.is_trying());
    drop(second);
    assert_eq!(line.hold.away(), Away::Disconnected);
}

/// Reconnect before the first login: nothing on the screen may show how that
/// ends, so a line does.
#[test]
fn the_end_of_a_first_login_is_told() {
    let line = Line::new();
    let told = |line: &Line, count: usize| {
        let mut all = Vec::new();
        line.connections.until("not told", || {
            all.extend(line.connections.told());
            (all.len() >= count).then_some(())
        });
        all
    };
    line.does(GONE);
    line.hold.reconnect_and_tell();
    let all = told(&line, 2);
    assert_eq!(all[0], "Connecting to web1…");
    assert!(all[1].starts_with("Could not reach web1"), "{all:?}");
    line.does(THERE);
    line.hold.reconnect_and_tell();
    assert_eq!(told(&line, 2), ["Connecting to web1…", "Connected to web1"]);
    // There is nothing to do, and nothing to tell.
    line.hold.reconnect_and_tell();
    assert_eq!(line.connections.told(), [""; 0]);
    // Where a dialog shows the end, no line does.
    let other = Line::new();
    other.does(GONE);
    other.hold.reconnect();
    other.hold.down();
    assert_eq!(other.connections.told(), [""; 0]);
}
