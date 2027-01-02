//! Unsaved edits after an ede that was killed, in windows on files of this computer.

use super::*;
use crate::editor::session::Rest;
use crate::{
    command::Command,
    document::{FaultInjector, IoPoint},
    editor::{
        search::{Operation, SearchRequest},
        shared::{CloseChoice, CloseCommand, CloseSummary, DeleteReply, DeleteRequest, Shared},
        tests::{contents, empty_coordinator},
    },
    recovery::{
        Options,
        catalog::registry::{Registry, Sought},
    },
    search::Query,
    stream::Startup,
};
use std::{
    fs,
    sync::{Condvar, Mutex},
};

mod cases;
mod lost;
mod quit;
mod random;

/// How often the windows here back up.
const INTERVAL: Duration = Duration::from_millis(20);

/// A profile, and a folder with files for its windows.
struct Place {
    root: tempfile::TempDir,
}

/// The disk of one window: it can refuse something, or keep somebody waiting.
#[derive(Debug, Default)]
pub(in crate::editor) struct Disk {
    state: Mutex<DiskState>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct DiskState {
    fails: Option<IoPoint>,
    /// How often that point works before.
    passes: usize,
    holds: Option<IoPoint>,
    /// ede is killed there: nothing is done any more, from this point on.
    dies: Option<IoPoint>,
    /// Somebody waits there.
    is_held: bool,
    /// The window was killed.
    is_dead: bool,
    /// What was done, one thing after the other.
    done: Vec<IoPoint>,
}

impl Disk {
    fn set(&self, change: impl FnOnce(&mut DiskState)) {
        change(&mut self.state.lock().unwrap());
        self.changed.notify_all();
    }

    fn fail(&self, point: impl Into<Option<IoPoint>>) {
        let point = point.into();
        self.set(|state| state.fails = point);
    }

    /// Who comes to this point waits there from now on.
    pub(in crate::editor) fn hold(&self, point: IoPoint) {
        self.set(|state| state.holds = Some(point));
    }

    fn release(&self) {
        self.set(|state| state.holds = None);
    }

    pub(in crate::editor) fn is_held(&self) -> bool {
        self.state.lock().unwrap().is_held
    }

    /// What the threads of a killed window still do comes to nothing.
    pub(in crate::editor) fn die(&self) {
        self.set(|state| state.is_dead = true);
    }
}

impl FaultInjector for Disk {
    fn check(&self, point: IoPoint) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.done.push(point);
        // Others who come by another point meanwhile do not change that.
        while state.holds == Some(point) && !state.is_dead {
            state.is_held = true;
            state = self.changed.wait(state).unwrap();
            state.is_held = false;
        }
        state.is_dead |= state.dies == Some(point);
        let is_over = state.passes == 0;
        if state.fails == Some(point) && !is_over {
            state.passes -= 1;
        }
        match state.is_dead || state.fails == Some(point) && is_over {
            true => Err(io::Error::other("No space left on device")),
            false => Ok(()),
        }
    }
}

/// One running ede.
struct Window {
    local: Coordinator,
    inbox: Receiver<Event>,
    /// For the profile, and for the files with their working files.
    profile: Arc<Disk>,
    files: Arc<Disk>,
    /// What the status row said without a tab.
    notices: Vec<String>,
    /// Why a tab could not be opened, as the alerts say it.
    alerts: Vec<String>,
    /// The number of its latest question.
    sequence: u64,
    /// The test expects failures.
    may_fail: bool,
}

impl Place {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
        }
    }

    fn profile(&self) -> PathBuf {
        self.root.path().join("state")
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn write(&self, name: &str, text: &str) {
        fs::write(self.path(name), text).unwrap();
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap()
    }

    /// `ede` with these files, in the folder with them.
    fn start(&self, names: &[&str]) -> Window {
        self.start_with(Startup {
            paths: names.iter().map(PathBuf::from).collect(),
            ..Startup::default()
        })
    }

    fn start_with(&self, startup: Startup) -> Window {
        self.start_at(INTERVAL, startup)
    }

    fn start_at(&self, interval: Duration, startup: Startup) -> Window {
        let (profile, files) = (Arc::<Disk>::default(), Arc::<Disk>::default());
        let shared = Shared::new(Options {
            root: self.profile(),
            interval,
            faults: Some(profile.clone()),
            ..Options::default()
        })
        .unwrap();
        let options = OpenOptions {
            working_directory: Some(shared.work().to_owned()),
            faults: Some(files.clone()),
            ..OpenOptions::default()
        };
        let mut local = empty_coordinator(options, Some(&self.profile()));
        let (events, inbox) = mpsc::sync_channel(1 << 12);
        local.events = events;
        local.shared = Some(shared);
        local.start_file_monitor().unwrap();
        local
            .start_with(self.root.path().to_owned(), startup)
            .unwrap();
        let mut window = Window {
            local,
            inbox,
            profile,
            files,
            notices: Vec::new(),
            alerts: Vec::new(),
            sequence: 0,
            may_fail: false,
        };
        window.step();
        window.settle();
        window
    }

    /// What is left in the folders of Instances that are no more: the lists and the
    /// folders of working files.
    fn left(&self) -> (usize, usize) {
        let instances = fs::read_dir(self.profile().join("instances")).unwrap();
        let (mut lists, mut folders) = (0, 0);
        for instance in instances {
            let path = instance.unwrap().path();
            lists += usize::from(path.join("backup").exists());
            if let Ok(work) = fs::read_dir(path.join("work")) {
                folders += work.count();
            }
        }
        (lists, folders)
    }
}

impl Coordinator {
    /// End as with `kill -9`: all files stay as they are. `cut` ends what its threads
    /// still do. They end as well: a process on a Mac can have a few thousand, and the
    /// tests kill hundreds of windows.
    pub(in crate::editor) fn kill(mut self, cut: impl FnOnce()) {
        let shared = self.shared.as_mut().unwrap();
        shared.kill();
        cut();
        shared.backup.rounds = None;
        self.service.abandon();
        drop((self.monitor.take(), self.server_monitor.take()));
        std::mem::forget(self);
    }
}

impl Window {
    fn act(&mut self, action: Action) {
        let subject = action.subject();
        if let Err(error) = self.local.action(action) {
            self.local.report_failure(subject, &error);
        }
    }

    fn step_unheard(&mut self) {
        assert!(self.local.poll_background(), "the storage is gone");
        thread::sleep(Duration::from_millis(1));
    }

    /// One look at everything that goes on.
    fn step(&mut self) {
        self.step_unheard();
        for event in self.inbox.try_iter() {
            match event {
                Event::Notice(text) => self.notices.push(text),
                Event::Failure(text) if !self.may_fail => panic!("{text}"),
                Event::TabOpenFailed(_, text) => self.alerts.push(text),
                _ => {}
            }
        }
    }

    #[track_caller]
    fn until(&mut self, what: &str, mut is_done: impl FnMut(&mut Self) -> bool) {
        let deadline = crate::test_support::deadline();
        while !is_done(self) {
            let told = (self.message(), &self.notices);
            assert!(Instant::now() < deadline, "{what}: {told:?}");
            self.step();
        }
    }

    /// Wait until the tab on screen has its text.
    #[track_caller]
    fn settle(&mut self) {
        self.until("nothing loaded", |window| !window.local.tab.screen.loading);
    }

    fn message(&self) -> &str {
        &self.local.tab.screen.message
    }

    #[track_caller]
    fn tab(&self, label: &str) -> TabId {
        let scope = self.local.session_scope();
        let mut tabs = self.local.tabs.iter().filter(|tab| tab.scope == scope);
        let tab = tabs.find(|tab| &*tab.label == label);
        tab.unwrap_or_else(|| panic!("no tab {label}")).id
    }

    fn labels(&self) -> Vec<String> {
        let scope = self.local.session_scope();
        let tabs = self.local.tabs.iter().filter(|tab| tab.scope == scope);
        tabs.map(|tab| tab.label.to_string()).collect()
    }

    /// The session with kept edits to this file.
    #[track_caller]
    fn with_kept(&self, name: &str) -> Id {
        let path = self.local.launch_directory.join(name);
        let shared = self.local.shared.as_ref().unwrap();
        let look =
            move |registry: &mut Registry| registry.with_edits(&Sought::Files(None, vec![path]));
        shared.profile().call(look).unwrap()[0].session
    }

    /// The labels of the tabs in this session.
    fn left_of(mut self, session: &str) -> Vec<String> {
        let session = self.session(session);
        self.act(Action::SelectSession(session));
        self.labels()
    }

    /// The session with this name.
    #[track_caller]
    fn session(&self, label: &str) -> Id {
        let shared = self.local.shared.as_ref().unwrap();
        let listed = shared.profile().call(|registry| registry.page(None));
        let found = listed.unwrap().into_iter().find(|row| row.label() == label);
        found.unwrap_or_else(|| panic!("no session {label}")).id
    }

    #[track_caller]
    fn show(&mut self, label: &str) {
        self.local.switch_tab(self.tab(label)).unwrap();
        self.settle();
    }

    /// Type `text` at the start of this tab.
    #[track_caller]
    fn edit(&mut self, label: &str, text: &str) {
        self.show(label);
        self.act(Action::Insert(text.into()));
    }

    #[track_caller]
    fn text(&mut self, label: &str) -> String {
        self.show(label);
        contents(&mut self.local)
    }

    /// Whether the tab has its `*`.
    fn is_modified(&mut self, label: &str) -> bool {
        let tab = self.tab(label);
        self.local.publish();
        let mut tabs = self.local.tab.screen.tabs.iter();
        tabs.find(|listed| listed.id == tab).unwrap().modified
    }

    /// Wait until the disk has all that there is to back up.
    #[track_caller]
    fn back_up(&mut self) {
        self.local.backups.hurry();
        self.step();
        self.until("no backup", |window| window.local.backups.is_settled());
    }

    /// Save the tab on screen, and wait for the end of it.
    #[track_caller]
    fn save(&mut self) -> SaveResult {
        self.inbox.try_iter().for_each(drop);
        self.act(Action::Save(None));
        self.saved()
    }

    #[track_caller]
    fn saved(&mut self) -> SaveResult {
        let deadline = crate::test_support::deadline();
        loop {
            for event in self.inbox.try_iter() {
                if let Event::Saved(_, result, _) = event {
                    return result;
                }
            }
            assert!(Instant::now() < deadline, "not saved: {}", self.message());
            self.step_unheard();
        }
    }

    /// End as with `kill -9`.
    fn kill(self) {
        self.local.kill(|| {
            self.profile.die();
            self.files.die();
        });
        std::mem::forget(self.inbox);
    }

    /// Have the editor do this as the interface asks for it, and wait for what it says
    /// about its question.
    #[track_caller]
    fn ask(&mut self, action: Action) -> Said {
        self.inbox.try_iter().for_each(drop);
        self.sequence += 1;
        self.local.active_sequence = self.sequence;
        self.act(action);
        self.hear()
    }

    #[track_caller]
    fn hear(&mut self) -> Said {
        let deadline = crate::test_support::deadline();
        loop {
            for event in self.inbox.try_iter() {
                return match event {
                    Event::Guard(_, after, true) => Said::Asks(after),
                    Event::KeptGuard(_, after) => Said::AsksAboutKept(after),
                    Event::Guard(_, after, false) | Event::Proceed(_, after) => Said::GoesOn(after),
                    Event::QuitTabs(_, tabs) => {
                        Said::Tabs(tabs.into_iter().map(|(tab, _)| tab).collect())
                    }
                    Event::QuitReady(_) => Said::Ready,
                    Event::AskAgain(tab) => Said::AsksAgain(tab),
                    Event::Saved(_, result, text) if result != SaveResult::Saved => {
                        Said::Fails(text)
                    }
                    Event::CloseSurvey(summary) => Said::Survey(summary),
                    Event::Closed(_, Ok(text)) => Said::Closed(text),
                    Event::Closed(_, Err(failure)) => Said::Fails(failure.message),
                    Event::NotKept(_, _, text)
                    | Event::Failure(text)
                    | Event::RemoveFailed(_, text) => Said::Fails(text),
                    _ => continue,
                };
            }
            assert!(Instant::now() < deadline, "no answer: {}", self.message());
            self.step_unheard();
        }
    }

    /// Answer a question, and those that follow for the same tab. Returns what comes
    /// then.
    #[track_caller]
    fn answer(&mut self, mut said: Said, answer: Answer) -> Said {
        loop {
            said = match (said, answer) {
                (Said::Asks(after), Discard) => self.ask(Action::Discard(after, None)),
                (Said::Asks(after), Save) => self.ask(Action::SaveGuard(after, None)),
                (Said::AsksAboutKept(after), Discard) => self.ask(Action::DiscardKept(after)),
                (said, _) => return said,
            };
        }
    }

    fn label_of(&self, tab: TabId) -> String {
        self.local.tabs.with_id(tab).unwrap().label.to_string()
    }

    /// Go through the questions of Quit until one has no answer here. Returns the file
    /// that this is about, if there is one.
    #[track_caller]
    fn quit_with(&mut self, answers: &[(&str, Answer)]) -> Option<String> {
        let mut said = self.ask(Action::Guard(After::Quit));
        let mut waiting = VecDeque::new();
        loop {
            said = match said {
                Said::Tabs(tabs) => {
                    waiting = tabs.into();
                    Said::GoesOn(After::Quit)
                }
                Said::GoesOn(_) => match waiting.pop_front() {
                    Some(tab) => self.ask(Action::Guard(After::QuitTab(tab))),
                    None => self.ask(Action::FinishQuit),
                },
                Said::Asks(after) | Said::AsksAboutKept(after) => {
                    let shown = self.local.tab.screen.tab.unwrap();
                    let label = self.label_of(after.target().unwrap_or(shown));
                    let answer = answers.iter().find(|(name, _)| *name == label);
                    let Some((_, answer)) = answer else {
                        return Some(label);
                    };
                    self.answer(said, *answer)
                }
                Said::Ready => return None,
                said => panic!("{said:?}"),
            };
        }
    }

    /// Quit with these answers.
    #[track_caller]
    fn quit(mut self, answers: &[(&str, Answer)]) {
        assert_eq!(self.quit_with(answers), None);
        self.local.close();
    }

    /// Close this tab. Returns why it stays, if it does.
    #[track_caller]
    fn close(&mut self, label: &str, answer: Answer) -> Result<(), Said> {
        let tab = self.tab(label);
        let said = self.ask(Action::Guard(After::Close(tab)));
        match self.answer(said, answer) {
            Said::GoesOn(_) => {}
            said => return Err(said),
        }
        self.inbox.try_iter().for_each(drop);
        self.act(Action::RemoveTab(tab));
        let deadline = crate::test_support::deadline();
        while self.local.tabs.with_id(tab).is_some() {
            assert!(Instant::now() < deadline, "not closed: {}", self.message());
            self.step_unheard();
            for event in self.inbox.try_iter() {
                match event {
                    Event::AskAgain(tab) => return Err(Said::AsksAgain(tab)),
                    Event::RemoveFailed(_, text)
                    | Event::RemoveKept { reason: text, .. }
                    | Event::Failure(text) => return Err(Said::Fails(text)),
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Close this session until a question has no answer here. Returns what is said
    /// then.
    #[track_caller]
    fn close_session(&mut self, session: Id, answers: &[(&str, Answer)]) -> Said {
        let said = self.ask(Action::CloseSession(CloseCommand::Survey(session)));
        let Said::Survey(summary) = said else {
            panic!("{said:?}");
        };
        let plan = summary.plan;
        let choice = CloseCommand::Choose(plan, CloseChoice::Close);
        let mut said = self.ask(Action::CloseSession(choice));
        loop {
            said = match said {
                Said::GoesOn(_) => self.ask(Action::CloseSession(CloseCommand::Step(plan))),
                Said::Asks(after) | Said::AsksAboutKept(after) => {
                    let label = self.label_of(after.target().unwrap());
                    let answer = answers.iter().find(|(name, _)| *name == label);
                    match answer {
                        Some((_, answer)) => self.answer(said, *answer),
                        None => return said,
                    }
                }
                said => return said,
            };
        }
    }

    #[track_caller]
    fn delete(&mut self, request: DeleteRequest) -> DeleteReply {
        self.inbox.try_iter().for_each(drop);
        self.act(Action::FolderDelete(request));
        let mut answers = self.inbox.try_iter();
        let answer = answers.find_map(|event| match event {
            Event::FolderDelete(_, reply) => Some(reply),
            _ => None,
        });
        answer.expect("an answer")
    }

    fn command(&mut self, command: Command) {
        self.act(Action::Command(command));
    }
}

/// What the interface hears about a question.
#[derive(Debug)]
#[expect(dead_code, reason = "a test that fails prints them")]
enum Said {
    /// About a tab with unsaved changes.
    Asks(After),
    /// About one with kept edits that go with it.
    AsksAboutKept(After),
    /// The tab has other kept edits by now.
    AsksAgain(TabId),
    GoesOn(After),
    /// Quit asks about each of these.
    Tabs(Vec<TabId>),
    Ready,
    Survey(Arc<CloseSummary>),
    Closed(String),
    Fails(String),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Answer {
    Save,
    Discard,
}
use Answer::{Discard, Save};

fn replace_all(from: &str, to: &str, operation: Operation) -> Action {
    Action::Search(SearchRequest {
        replacement_scope: None,
        navigation: None,
        query: Query {
            literal: from.into(),
            ..Query::default()
        },
        replacement: to.into(),
        all: true,
        operation,
        browse: true,
        expected: None,
        folder: None,
        count: None,
    })
}

/// C1: a file with unsaved edits is as it was after a crash, and its tab has them,
/// with the caret, one Undo to the file, and a Save that works.
#[test]
fn unsaved_edits_are_back_after_a_crash() {
    let place = Place::new();
    place.write("a.txt", "one\ntwo\n");
    let mut window = place.start(&["a.txt"]);
    window.edit("a.txt", "typed ");
    window.back_up();
    window.kill();
    assert_eq!(place.read("a.txt"), "one\ntwo\n");

    let mut window = place.start(&["a.txt"]);
    assert_eq!(window.message(), "Restored your unsaved edits to a.txt");
    assert_eq!(window.labels(), ["a.txt"]);
    assert!(window.is_modified("a.txt"));
    assert_eq!(window.text("a.txt"), "typed one\ntwo\n");
    assert_eq!(window.local.tab.screen.position.caret, 6);
    window.command(Command::Undo);
    assert_eq!(window.text("a.txt"), "one\ntwo\n");
    window.command(Command::Redo);
    assert_eq!(window.text("a.txt"), "typed one\ntwo\n");
    assert_eq!(window.save(), SaveResult::Saved);
    assert_eq!(place.read("a.txt"), "typed one\ntwo\n");
    assert!(!window.is_modified("a.txt"));
    window.quit(&[]);
    assert_eq!(place.left(), (0, 0));

    let mut window = place.start(&["a.txt"]);
    assert_eq!(window.text("a.txt"), "typed one\ntwo\n");
    assert!(!window.is_modified("a.txt"));
}

/// C1: the same for changes that Replace All made in twenty files of two sessions,
/// of which most are asleep.
#[test]
fn edits_by_replace_all_are_back_in_every_tab() {
    let place = Place::new();
    let mut window = place.start(&[]);
    let names: Vec<_> = (0..20).map(|number| format!("{number}.txt")).collect();
    let first = window.local.session_scope().unwrap();
    for (number, name) in names.iter().enumerate() {
        if number == 10 {
            window.act(Action::NewSession("Other".into()));
        }
        place.write(name, &format!("word {number}\n"));
        window.local.open_and_switch(&place.path(name)).unwrap();
        window.settle();
        if number % 10 == 9 {
            for operation in [Operation::First, Operation::ReplaceAll] {
                window.act(replace_all("word", "replaced", operation));
                window.until("nothing replaced", |window| !window.local.search.busy());
            }
        }
    }
    assert!(window.local.awake.len() < 15);
    window.back_up();
    window.kill();

    let mut window = place.start(&[]);
    assert_eq!(
        window.message(),
        "Restored your unsaved edits to 0.txt and 19 other files, 10 of them in the session Other",
    );
    for (session, names) in [(None, &names[10..]), (Some(first), &names[..10])] {
        let session = session.unwrap_or_else(|| window.session("Other"));
        window.act(Action::SelectSession(session));
        window.settle();
        for name in names {
            let number = name.trim_end_matches(".txt");
            assert!(window.is_modified(name), "{name}");
            assert_eq!(window.text(name), format!("replaced {number}\n"));
            assert_eq!(place.read(name), format!("word {number}\n"));
        }
    }
}

/// C11: two windows start at the same time after a crash. The edits are there once, and
/// both windows can show them.
#[test]
fn two_starts_at_the_same_time_find_the_edits_once() {
    for _ in 0..5 {
        let place = Place::new();
        let (first, second) = both_edited(&place);
        first.kill();
        second.kill();
        thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    let mut window = place.start(&[]);
                    let session = window.with_kept("a.txt");
                    // It is refused while the other window changes the catalog.
                    window.may_fail = true;
                    window.until("not shown", |window| {
                        window.act(Action::SelectSession(session));
                        window.local.session_scope() == Some(session)
                    });
                    assert_eq!(window.text("a.txt"), "her file\n");
                    window.kill();
                });
            }
        });
        let mut window = place.start(&["a.txt"]);
        assert_eq!(window.text("a.txt"), "her file\n");
        let shared = window.local.shared.as_ref().unwrap();
        let sought = Sought::Files(None, vec![place.path("a.txt")]);
        let look_for = move |registry: &mut Registry| registry.with_edits(&sought);
        let found = shared.profile().call(look_for).unwrap();
        let mut labels: Vec<_> = found.into_iter().map(|edits| edits.label).collect();
        labels.sort();
        assert_eq!(labels, ["Recovered edits", "Session 1"]);
        window.kill();
    }
}

/// C18: nothing is written while nothing changes, whatever the user looks at.
#[test]
fn an_idle_window_writes_nothing() {
    let place = Place::new();
    place.write("b.txt", "other\n");
    let mut window = place.edited("a.txt");
    window.local.open_and_switch(&place.path("b.txt")).unwrap();
    window.settle();
    window.back_up();
    let written = window.profile.state.lock().unwrap().done.len();
    let end = Instant::now() + 10 * INTERVAL;
    while Instant::now() < end {
        window.step();
    }
    for name in ["a.txt", "b.txt"] {
        window.show(name);
        window.back_up();
    }
    // A look at the list of the Tabs is no change of it.
    let mut more = window.profile.state.lock().unwrap().done[written..].to_vec();
    more.retain(|point| *point != IoPoint::CatalogLook);
    assert!(more.is_empty(), "{more:?}");
    window.kill();
}

/// C18: how long a backup takes and holds up the window does not depend on the size of
/// the file.
#[test]
#[ignore = "run in release mode; prints how long the backup of a file of 1 GiB takes"]
fn how_long_a_large_file_takes() {
    for len in [1 << 10, 1 << 30] {
        let place = Place::new();
        let line = "a line of a large file\n";
        fs::write(place.path("a.txt"), line.repeat(len / line.len())).unwrap();
        let mut window = place.start_at(Duration::from_secs(10_000), Startup::default());
        let path = place.path("a.txt");
        window.local.open_and_switch(&path).unwrap();
        while window.local.tab.screen.loading {
            window.step_unheard();
        }
        for round in 0..3 {
            window.act(Action::Insert("my ".into()));
            window.local.backups.hurry();
            let (started, mut longest) = (Instant::now(), Duration::ZERO);
            loop {
                let step = Instant::now();
                assert!(window.local.poll_background());
                longest = longest.max(step.elapsed());
                if window.local.backups.is_settled() {
                    break;
                }
                thread::sleep(Duration::from_millis(1));
            }
            let took = started.elapsed();
            println!("{len} bytes, backup {round}: {took:?} with steps of up to {longest:?}");
        }
        window.kill();
    }
}

/// C18, C19: the backup of many tabs holds nobody up, neither the user nor a save, and
/// the start after a crash does not either.
#[test]
fn many_tabs_are_backed_up_and_back() {
    back_up_many(100);
}

#[test]
#[ignore = "prints how long 2,000 tabs take"]
fn how_long_many_tabs_take() {
    back_up_many(2_000);
}

fn back_up_many(tabs: usize) {
    let place = Place::new();
    let names: Vec<_> = (0..tabs).map(|number| format!("{number}.txt")).collect();
    for name in &names {
        place.write(name, "word\n");
    }
    // Longer than the changes take, so that all of them are backed up together, which
    // is more than ever comes.
    let interval = Duration::from_secs(10_000);
    let startup = Startup {
        paths: names.iter().map(PathBuf::from).collect(),
        ..Startup::default()
    };
    let mut window = place.start_at(interval, startup);
    for operation in [Operation::First, Operation::ReplaceAll] {
        window.act(replace_all("word", "text", operation));
        while window.local.search.busy() || window.local.search.scanning() {
            window.step_unheard();
        }
    }
    assert_eq!(window.local.search.status.changed, tabs);
    assert!(window.local.backups.rows.is_empty());

    window.inbox.try_iter().for_each(drop);
    let started = Instant::now();
    window.local.backups.hurry();
    window.act(Action::Save(None));
    let (mut longest, mut saved) = (Duration::ZERO, None);
    loop {
        let step = Instant::now();
        assert!(window.local.poll_background());
        longest = longest.max(step.elapsed());
        for event in window.inbox.try_iter() {
            if let Event::Saved(_, result, _) = event {
                assert_eq!(result, SaveResult::Saved);
                saved = Some(started.elapsed());
            }
        }
        if saved.is_some() && window.local.backups.is_settled() {
            break;
        }
        thread::sleep(Duration::from_millis(1));
    }
    let backed_up = started.elapsed();
    assert_eq!(window.local.backups.rows.len(), tabs);
    window.kill();

    let started = Instant::now();
    let mut window = place.start(&["1.txt"]);
    let is_back = started.elapsed();
    println!(
        "{tabs} tabs were backed up in {backed_up:?} with steps of up to {longest:?}, \
         and a save took {:?}. They were back in {is_back:?}",
        saved.unwrap()
    );
    let told = window.message();
    assert!(told.contains(" other files"), "{told}");
    let last = names.last().unwrap();
    for name in ["0.txt", "1.txt", last] {
        assert_eq!(window.text(name), "text\n");
        assert_eq!(window.is_modified(name), name != "0.txt");
        let is_saved = place.read(name) == "text\n";
        assert_eq!(is_saved, name == "0.txt");
    }
}

/// How the file is after the crash, and what the tab says then.
#[derive(Clone, Copy, Debug)]
enum Since {
    Unchanged,
    /// Another file with the same text.
    Written,
    /// What the user was about to save is there.
    Saved,
    Changed,
    /// The same size and times, and another text.
    ChangedUnseen,
    Gone,
    AFolder,
    /// A link to a file with the same text.
    ALink,
}

/// C3: what became of a file decides what its tab says, and Save writes over nothing
/// that somebody else has put there.
#[test]
fn the_file_is_compared_before_a_save() {
    use Since::*;
    let outcomes = [
        Unchanged,
        Written,
        Saved,
        Changed,
        ChangedUnseen,
        Gone,
        AFolder,
        ALink,
    ];
    for (since, is_named) in outcomes
        .into_iter()
        .flat_map(|since| [(since, true), (since, false)])
    {
        let place = Place::new();
        place.write("a.txt", "one\n");
        let mut window = place.start(&[]);
        let session = window.local.session_scope();
        window.local.open_and_switch(&place.path("a.txt")).unwrap();
        window.edit("a.txt", "my ");
        window.back_up();
        window.kill();
        let path = place.path("a.txt");
        let replace = |text: &str| {
            place.write("new", text);
            fs::rename(place.path("new"), &path).unwrap();
        };
        match since {
            Unchanged => {}
            Written => replace("one\n"),
            Saved => replace("my one\n"),
            Changed => replace("other\n"),
            ChangedUnseen => {
                let before = fs::metadata(&path).unwrap();
                fs::write(&path, "two\n").unwrap();
                let file = fs::File::options().write(true).open(&path).unwrap();
                file.set_modified(before.modified().unwrap()).unwrap();
            }
            Gone => fs::remove_file(&path).unwrap(),
            AFolder => {
                fs::remove_file(&path).unwrap();
                fs::create_dir(&path).unwrap();
            }
            ALink => {
                replace("one\n");
                fs::rename(&path, place.path("elsewhere")).unwrap();
                std::os::unix::fs::symlink("elsewhere", &path).unwrap();
            }
        }

        let what = format!("{since:?}, named: {is_named}");
        let mut window = place.start(if is_named { &["a.txt"] } else { &[] });
        let goes_on = matches!(since, Unchanged | Written | Saved);
        assert_eq!(
            window.local.session_scope() == session,
            goes_on || !is_named,
            "{what}"
        );
        if window.local.session_scope() != session {
            let told = window.notices.join("\n") + window.message();
            let there = "Unsaved edits to a.txt are in the session default";
            assert!(
                told.contains("Restored your unsaved edits to a.txt"),
                "{what}: {told}"
            );
            assert!(
                told.contains("in the session default"),
                "{what}: {told} {there}"
            );
            window.act(Action::SelectSession(session.unwrap()));
        }
        window.show("a.txt");
        let restored = "Restored your unsaved edits to a.txt";
        let expected = match since {
            Unchanged | Written => restored.to_owned(),
            Saved => "Your edits to a.txt are already saved".to_owned(),
            Changed | ChangedUnseen => format!(
                "{restored}. The file changed on disk meanwhile, so Save will not write over it."
            ),
            Gone => format!("{restored}. The file is gone, Save As writes it again."),
            AFolder | ALink => format!("{restored}. The file could not be compared ("),
        };
        assert!(
            window.message().starts_with(&expected),
            "{what}: {}",
            window.message()
        );
        assert_eq!(window.text("a.txt"), "my one\n", "{what}");
        assert_eq!(
            window.is_modified("a.txt"),
            !matches!(since, Saved),
            "{what}"
        );

        if !matches!(since, Saved) {
            // It is still there after Undo, whatever ede finds in the file.
            window.command(Command::Undo);
            assert_eq!(window.text("a.txt"), "one\n", "{what}");
            window.local.look_at_file_now();
            for _ in 0..30 {
                window.step();
            }
            window.command(Command::Redo);
            assert_eq!(window.text("a.txt"), "my one\n", "{what}");
        }
        let result = window.save();
        match since {
            Unchanged | Written | Saved => {
                assert_eq!(result, SaveResult::Saved, "{what}");
                assert_eq!(place.read("a.txt"), "my one\n", "{what}");
            }
            _ => {
                // There is no saved version to open when the file is gone.
                assert!(
                    match since {
                        Gone => matches!(result, SaveResult::Failed),
                        _ => matches!(result, SaveResult::Conflict(_)),
                    },
                    "{what}: {result:?}"
                );
                assert!(window.is_modified("a.txt"), "{what}");
                match since {
                    Changed => assert_eq!(place.read("a.txt"), "other\n"),
                    ChangedUnseen => assert_eq!(place.read("a.txt"), "two\n"),
                    Gone => assert!(!path.exists()),
                    AFolder => assert!(path.is_dir()),
                    _ => {
                        assert!(path.is_symlink());
                        assert_eq!(place.read("elsewhere"), "one\n");
                    }
                }
            }
        }
    }
}

impl Place {
    /// A window with this file, whose text is `file` with `my ` before it.
    fn edited(&self, name: &str) -> Window {
        self.write(name, "file\n");
        let mut window = self.start(&[name]);
        window.edit(name.rsplit('/').next().unwrap(), "my ");
        window.back_up();
        window
    }

    /// The same in a session where the edits came back from a crash before.
    fn edited_again(&self, name: &str) -> Window {
        self.edited(name).kill();
        let mut window = self.start(&[name]);
        assert_eq!(window.text(name), "my file\n");
        window
    }

    /// Nothing is left in the profile by those that ended, once ede has started again.
    #[track_caller]
    fn is_clean(&self) {
        self.start(&[]).quit(&[]);
        assert_eq!(self.left(), (0, 0));
    }

    /// What the tab has after a start, and whether it is unsaved.
    #[track_caller]
    fn after_start(&self, name: &str) -> (String, bool) {
        let mut window = self.start(&[name]);
        let there = (window.text(name), window.is_modified(name));
        window.kill();
        there
    }
}

fn unsaved(text: &str) -> (String, bool) {
    (text.to_owned(), true)
}

fn saved(text: &str) -> (String, bool) {
    (text.to_owned(), false)
}

/// The ways to have unsaved edits: typed, and restored after a crash.
type Edited = fn(&Place, &str) -> Window;
const EDITED: [Edited; 2] = [Place::edited, Place::edited_again];

/// C4: what was discarded with a tab does not come back.
#[test]
fn edits_discarded_with_their_tab_stay_away() {
    for edited in EDITED {
        let place = Place::new();
        let mut window = edited(&place, "a.txt");
        window.close("a.txt", Discard).unwrap();
        window.kill();
        assert_eq!(place.after_start("a.txt"), saved("file\n"));
        place.is_clean();
    }
}

/// C4: a close is refused when the list can not say that the edits are discarded, since
/// they would come back after a crash. After a Quit there is no list any more.
#[test]
fn a_close_needs_the_list() {
    for edited in EDITED {
        let place = Place::new();
        let mut window = edited(&place, "a.txt");
        window.profile.fail(IoPoint::BackupWrite);
        window.may_fail = true;
        let said = window.close("a.txt", Discard).unwrap_err();
        let Said::Fails(text) = said else {
            panic!("{said:?}");
        };
        assert!(text.contains("No space left on device"), "{text}");
        assert_eq!(window.text("a.txt"), "my file\n");
        assert!(window.is_modified("a.txt"));

        assert_eq!(window.quit_with(&[("a.txt", Discard)]), None);
        window.local.close();
        assert_eq!(place.left(), (0, 0));
        assert_eq!(place.after_start("a.txt"), saved("file\n"));
    }
}

/// C4: nor what was discarded with a session.
#[test]
fn edits_discarded_with_their_session_stay_away() {
    for edited in EDITED {
        let place = Place::new();
        let mut window = edited(&place, "a.txt");
        let session = window.local.session_scope().unwrap();
        let said = window.close_session(session, &[("a.txt", Discard)]);
        assert!(matches!(said, Said::Closed(_)), "{said:?}");
        window.kill();
        assert_eq!(place.after_start("a.txt"), saved("file\n"));
        place.is_clean();
    }
}

/// C4: a crash between the list, which says what was discarded, and the change of the
/// saved tab, which still names it.
#[test]
fn discarded_edits_stay_away_when_their_row_does_not_know() {
    let close_tab = |window: &mut Window| {
        window.close("a.txt", Discard).unwrap_err();
    };
    let close_session = |window: &mut Window| {
        let session = window.local.session_scope().unwrap();
        let said = window.close_session(session, &[("a.txt", Discard)]);
        assert!(!matches!(said, Said::Closed(_)), "{said:?}");
    };
    let closes: [&dyn Fn(&mut Window); 2] = [&close_tab, &close_session];
    for edited in EDITED {
        for close in closes {
            let place = Place::new();
            let mut window = edited(&place, "a.txt");
            window
                .profile
                .set(|state| state.dies = Some(IoPoint::JournalWrite));
            close(&mut window);
            assert!(window.profile.state.lock().unwrap().is_dead);
            window.kill();
            assert_eq!(place.after_start("a.txt"), saved("file\n"));
            place.is_clean();
        }
    }
}

/// C4: nor what was discarded at Quit, however ede ends after that.
#[test]
fn edits_discarded_at_quit_stay_away() {
    for edited in EDITED {
        for is_killed in [false, true] {
            let place = Place::new();
            let mut window = edited(&place, "a.txt");
            assert_eq!(window.quit_with(&[("a.txt", Discard)]), None);
            if is_killed {
                window.step();
                window.kill();
            } else {
                window.local.close();
                assert_eq!(place.left(), (0, 0));
            }
            assert_eq!(place.after_start("a.txt"), saved("file\n"));
            place.is_clean();
        }
    }
}

/// C5: what nobody has decided for good comes back, also after a first answer.
#[test]
fn undecided_edits_come_back() {
    for edited in EDITED {
        for closes in [false, true] {
            let place = Place::new();
            let mut window = edited(&place, "a.txt");
            place.write("b.txt", "file\n");
            window.local.open_and_switch(&place.path("b.txt")).unwrap();
            window.edit("b.txt", "my ");
            window.back_up();
            let session = window.local.session_scope().unwrap();
            if closes {
                let said = window.close_session(session, &[("a.txt", Discard)]);
                assert!(matches!(said, Said::Asks(_)), "{said:?}");
            } else {
                let asked = window.quit_with(&[("a.txt", Discard)]);
                assert_eq!(asked.as_deref(), Some("b.txt"));
            }
            window.step();
            window.kill();

            let mut window = place.start(&["b.txt"]);
            for name in ["a.txt", "b.txt"] {
                assert!(window.is_modified(name));
                assert_eq!(window.text(name), "my file\n");
            }
        }
    }
}

/// C5: Quit is given up after a Discard, and the edits are unsaved as before.
#[test]
fn a_quit_that_was_given_up_ends_nothing() {
    for edited in EDITED {
        let place = Place::new();
        let mut window = edited(&place, "a.txt");
        place.write("b.txt", "file\n");
        window.local.open_and_switch(&place.path("b.txt")).unwrap();
        window.edit("b.txt", "my ");
        window.quit_with(&[("a.txt", Discard)]);
        window.act(Action::CancelGuard);
        window.back_up();
        window.kill();
        assert_eq!(place.after_start("a.txt"), unsaved("my file\n"));
    }
}

/// C4: the profile can not be written any more at the end of Quit. What was discarded
/// goes at the next start.
#[test]
fn a_quit_without_its_rows_is_completed_at_the_next_start() {
    let mut was_left = false;
    for passes in 0..6 {
        let place = Place::new();
        let mut window = place.edited_again("a.txt");
        window.profile.set(|state| {
            (state.fails, state.passes) = (Some(IoPoint::JournalWrite), passes);
        });
        let said = window.ask(Action::Guard(After::Quit));
        window.answer(said, Discard);
        match window.ask(Action::FinishQuit) {
            Said::Ready => window.local.close(),
            said => {
                assert!(matches!(said, Said::Fails(_)), "{said:?}");
                window.kill();
                assert_eq!(place.after_start("a.txt"), unsaved("my file\n"));
                continue;
            }
        }
        // The folder is that of the kept edits, which the row still has.
        was_left |= place.left() == (1, 1);
        assert_eq!(place.after_start("a.txt"), saved("file\n"), "{passes}");
        place.is_clean();
    }
    assert!(was_left);
}

/// C5: Quit fails at its last step and the user goes on.
#[test]
fn a_quit_that_failed_backs_up_again() {
    for edited in EDITED {
        for typed in [false, true] {
            let place = Place::new();
            let mut window = edited(&place, "a.txt");
            window.profile.fail(IoPoint::JournalWrite);
            let said = window.ask(Action::Guard(After::Quit));
            let said = window.answer(said, Discard);
            assert!(matches!(said, Said::GoesOn(_)), "{said:?}");
            let said = window.ask(Action::FinishQuit);
            assert!(matches!(said, Said::Fails(_)), "{said:?}");
            window.profile.fail(None);
            window.act(Action::CancelGuard);
            if typed {
                window.act(Action::Insert("more ".into()));
            }
            window.back_up();
            window.kill();
            let text = if typed { "my more file\n" } else { "my file\n" };
            assert_eq!(place.after_start("a.txt"), unsaved(text));
        }
    }
}

/// C6: after a crash at any step of a save ede knows its own text in the file.
#[test]
fn a_crash_during_a_save_is_no_change_by_others() {
    use IoPoint::*;
    for edited in EDITED {
        for point in [Sync, Metadata, Publish, DirectorySync, Verify] {
            for typed in [false, true] {
                let what = format!("{point:?}, typed: {typed}");
                let place = Place::new();
                let mut window = edited(&place, "a.txt");
                window.act(Action::Insert("new ".into()));
                window.files.hold(point);
                window.act(Action::Save(None));
                window.until(&what, |window| window.files.is_held());
                if matches!(point, Sync | Metadata) {
                    // The save has not come to where it waits for its backup.
                    window.back_up();
                }
                if typed {
                    window.act(Action::Insert("more ".into()));
                    // The backup needs none of the points of a save.
                    window.back_up();
                }
                let is_there = place.read("a.txt") == "my new file\n";
                assert_eq!(is_there, matches!(point, DirectorySync | Verify), "{what}");
                window.kill();

                let mut window = place.start(&["a.txt"]);
                let text = if typed {
                    "my new more file\n"
                } else {
                    "my new file\n"
                };
                assert_eq!(window.text("a.txt"), text, "{what}");
                let is_saved = is_there && !typed;
                let message = match is_saved {
                    true => "Your edits to a.txt are already saved",
                    false => "Restored your unsaved edits to a.txt",
                };
                assert_eq!(window.message(), message, "{what}");
                assert_eq!(window.is_modified("a.txt"), !is_saved, "{what}");
                assert_eq!(window.save(), SaveResult::Saved, "{what}");
                assert_eq!(place.read("a.txt"), text, "{what}");
                window.kill();
                assert_eq!(place.after_start("a.txt"), saved(text), "{what}");
            }
        }
    }
}

/// C6: what was saved does not come back, and what was typed after that does.
#[test]
fn saved_edits_stay_away() {
    for edited in EDITED {
        for typed in [false, true] {
            let place = Place::new();
            let mut window = edited(&place, "a.txt");
            assert_eq!(window.save(), SaveResult::Saved);
            if typed {
                window.act(Action::Insert("more ".into()));
            }
            window.back_up();
            window.kill();
            let expected = match typed {
                true => unsaved("my more file\n"),
                false => saved("my file\n"),
            };
            assert_eq!(place.after_start("a.txt"), expected);
        }
    }
}

/// C6: edits that were saved as another file do not come back for the one that they were
/// made in, which somebody else has changed.
#[test]
fn edits_saved_as_another_file_stay_away() {
    for edited in EDITED {
        let place = Place::new();
        let mut window = edited(&place, "a.txt");
        place.write("a.txt", "theirs\n");
        assert!(matches!(window.save(), SaveResult::Conflict(_)));
        window.act(Action::CancelGuard);
        window.act(Action::Save(Some(place.path("b.txt"))));
        assert_eq!(window.saved(), SaveResult::Saved);
        window.kill();
        assert_eq!(place.read("a.txt"), "theirs\n");
        assert_eq!(place.after_start("a.txt"), saved("theirs\n"));
        assert_eq!(place.after_start("b.txt"), saved("my file\n"));
        place.is_clean();
    }
}

/// Edits that were saved as a copy are over once the tab has the text of its file, also
/// when a crash comes before the next comparison. Those that are still in the tab stay.
#[test]
fn edits_saved_as_a_copy_end_with_the_reload() {
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum After {
        Reloaded,
        NotReloaded,
        Typed,
    }
    for after in [After::Reloaded, After::NotReloaded, After::Typed] {
        let place = Place::new();
        place.write("a.txt", "file\n");
        let startup = Startup {
            paths: vec!["a.txt".into()],
            ..Startup::default()
        };
        // Nothing is compared but when the test asks for it.
        let mut window = place.start_at(Duration::from_secs(3_600), startup);
        window.edit("a.txt", "my ");
        window.back_up();
        place.write("a.txt", "theirs\n");
        let SaveResult::Conflict(conflict) = window.save() else {
            panic!("{}", window.message());
        };
        if after == After::NotReloaded {
            fs::remove_file(place.path("a.txt")).unwrap();
            window.may_fail = true;
        }
        window.act(Action::SaveConflictCopy(conflict, place.path("b.txt")));
        if after == After::Typed {
            window.act(Action::Insert("more ".into()));
        }
        let id = window.tab("a.txt");
        window.until("no copy", |window| {
            let local = &window.local;
            let state = local.state(id).unwrap();
            let is_idle = local.saving.is_none() && local.opening.is_none();
            is_idle && state.reopen.is_none() && place.path("b.txt").exists()
        });
        let message = &window.local.state(id).unwrap().screen.message;
        let is_reloaded = message == "Copy saved; original reloaded";
        assert_eq!(is_reloaded, after == After::Reloaded, "{message}");
        if after == After::Typed {
            window.back_up();
        }
        window.until("no note", |window| window.local.backups.is_settled());
        let session = window.local.session_scope().unwrap();
        window.kill();
        assert_eq!(place.read("b.txt"), "my file\n");
        let expected = match after {
            After::Reloaded => saved("theirs\n"),
            After::NotReloaded => unsaved("my file\n"),
            After::Typed => unsaved("my more file\n"),
        };
        // `ede a.txt` would open a changed file in another session.
        let mut window = place.start(&[]);
        window.act(Action::SelectSession(session));
        let there = (window.text("a.txt"), window.is_modified("a.txt"));
        assert_eq!(there, expected, "{after:?}");
        window.kill();
    }
}

/// C6: a save goes on although its backup fails.
#[test]
fn a_save_does_not_depend_on_its_backup() {
    let place = Place::new();
    place.write("a.txt", "file\n");
    let mut window = place.start(&["a.txt"]);
    window.profile.fail(IoPoint::BackupWrite);
    window.edit("a.txt", "my ");
    assert_eq!(window.save(), SaveResult::Saved);
    assert_eq!(place.read("a.txt"), "my file\n");
}

/// C7: Undo to the saved text ends the backup, and only that.
#[test]
fn edits_that_were_undone_stay_away() {
    let place = Place::new();
    let mut window = place.edited("a.txt");
    window.command(Command::Undo);
    window.back_up();
    window.kill();
    assert_eq!(place.after_start("a.txt"), saved("file\n"));

    // Only a save or a discard ends kept edits.
    let place = Place::new();
    let mut window = place.edited_again("a.txt");
    window.command(Command::Undo);
    window.back_up();
    window.kill();
    assert_eq!(place.after_start("a.txt"), unsaved("my file\n"));

    let mut window = place.start(&["a.txt"]);
    window.edit("a.txt", "more ");
    window.back_up();
    window.command(Command::Undo);
    window.back_up();
    window.kill();
    assert_eq!(place.after_start("a.txt"), unsaved("my file\n"));
}

/// C14: a second crash takes nothing, and nothing comes twice.
#[test]
fn edits_survive_one_crash_after_the_other() {
    let place = Place::new();
    let mut window = place.edited_again("a.txt");
    window.edit("a.txt", "more ");
    window.back_up();
    window.kill();
    for _ in 0..3 {
        assert_eq!(place.after_start("a.txt"), unsaved("my more file\n"));
    }
    let window = place.start(&["a.txt"]);
    assert_eq!(window.labels(), ["a.txt"]);
    window.quit(&[("a.txt", Discard)]);
    assert_eq!(place.after_start("a.txt"), saved("file\n"));
}

/// C14: they stay when ede quits without having shown them.
#[test]
fn edits_that_nobody_looked_at_stay() {
    let place = Place::new();
    let mut window = place.edited("a.txt");
    window.act(Action::NewSession("Other".into()));
    window.kill();
    // The new session is on screen.
    let mut window = place.start_with(Startup {
        folder: Some(place.root.path().to_owned()),
        ..Startup::default()
    });
    assert_eq!(window.quit_with(&[]), None);
    window.local.close();
    assert_eq!(place.after_start("a.txt"), unsaved("my file\n"));
}

impl Window {
    /// Have this tab in a second window of the same profile.
    fn beside(&self, place: &Place, name: &str) -> Window {
        let mut window = place.start(&[]);
        let session = self.local.session_scope().unwrap();
        window.act(Action::SelectSession(session));
        window.show(name);
        window
    }

    /// Give the window time to notice what others have done.
    fn wait(&mut self) {
        let shared = self.local.shared.as_mut().unwrap();
        shared.look_for_ended_now();
        for _ in 0..40 {
            self.step();
        }
    }
}

/// C12: a window that is open all the time gets the edits of one that was killed, in
/// a tab without changes: on screen, asleep, or not shown yet.
#[test]
fn another_window_takes_the_edits_over() {
    for shown in [true, false] {
        let place = Place::new();
        let first = place.edited("a.txt");
        let mut second = first.beside(&place, "a.txt");
        assert_eq!(second.text("a.txt"), "file\n");
        if !shown {
            place.write("b.txt", "other\n");
            second.local.open_and_switch(&place.path("b.txt")).unwrap();
            second.settle();
        }
        first.kill();
        second.until("not taken over", |window| window.is_modified("a.txt"));
        if shown {
            second.until("not told", |window| {
                window.message() == "Restored your unsaved edits to a.txt"
            });
        } else {
            let told = ["Restored your unsaved edits to a.txt"];
            second.until("not told", |window| window.notices == told);
        }
        assert_eq!(second.text("a.txt"), "my file\n");
        assert_eq!(second.save(), SaveResult::Saved);
        assert_eq!(place.read("a.txt"), "my file\n");
        second.quit(&[]);
        assert_eq!(place.after_start("a.txt"), saved("my file\n"));
        place.is_clean();
    }
}

/// C12: a tab with changes of its own keeps them, and closing it asks about the
/// others.
#[test]
fn a_tab_with_changes_keeps_its_own() {
    let place = Place::new();
    let first = place.edited("a.txt");
    let session = first.local.session_scope().unwrap();
    let mut second = first.beside(&place, "a.txt");
    second.edit("a.txt", "her ");
    first.kill();
    let told = "Other unsaved edits to a.txt are kept with its Tab. Closing it asks about them";
    second.until("not told", |window| window.notices == [told]);
    assert_eq!(second.text("a.txt"), "her file\n");
    second.back_up();
    let tab = second.tab("a.txt");
    let said = second.ask(Action::Guard(After::Close(tab)));
    assert!(matches!(said, Said::Asks(_)), "{said:?}");
    let Said::Asks(after) = said else { panic!() };
    let said = second.ask(Action::Discard(after, None));
    assert!(matches!(said, Said::AsksAboutKept(_)), "{said:?}");
    second.act(Action::CancelGuard);

    // Neither text is lost when this one is killed, too.
    second.back_up();
    second.kill();
    let mut window = place.start(&["a.txt"]);
    let apart = "Other unsaved edits to a.txt are in the session Recovered edits";
    let told = window.notices.join("\n");
    assert!(told.contains(apart), "{told}");
    let mut texts = Vec::new();
    for session in [session, window.session("Recovered edits")] {
        window.act(Action::SelectSession(session));
        assert!(window.is_modified("a.txt"));
        texts.push(window.text("a.txt"));
    }
    assert_eq!(texts, ["my file\n", "her file\n"]);
    assert_eq!(place.read("a.txt"), "file\n");
}

/// C12: a close right after the crash asks about the edits, before the window has
/// noticed them.
#[test]
fn a_close_right_after_a_crash_asks() {
    for closes_session in [false, true] {
        let place = Place::new();
        let first = place.edited("a.txt");
        let mut second = first.beside(&place, "a.txt");
        second.local.shared.as_mut().unwrap().look_for_ended_late();
        first.kill();
        if closes_session {
            let session = second.local.session_scope().unwrap();
            let said = second.close_session(session, &[]);
            assert!(!matches!(said, Said::Closed(_)), "{said:?}");
        } else {
            let said = second.close("a.txt", Discard).unwrap_err();
            assert!(matches!(said, Said::AsksAgain(_)), "{said:?}");
        }
        second.kill();
        assert_eq!(place.after_start("a.txt"), unsaved("my file\n"));
    }
}

/// C14: two windows have the same restored edits, and both are killed.
#[test]
fn edits_that_two_windows_have_come_back_once() {
    for typed in [None, Some(false), Some(true)] {
        let place = Place::new();
        let mut first = place.edited_again("a.txt");
        let mut second = first.beside(&place, "a.txt");
        assert_eq!(second.text("a.txt"), "my file\n");
        let mut expected = "my file\n";
        if let Some(first_one) = typed {
            let window = if first_one { &mut first } else { &mut second };
            window.act(Action::Insert("more ".into()));
            expected = "my more file\n";
        }
        first.back_up();
        second.back_up();
        first.kill();
        second.wait();
        second.back_up();
        second.kill();
        let mut window = place.start(&["a.txt"]);
        assert_eq!(window.text("a.txt"), expected, "{typed:?}");
        assert!(window.is_modified("a.txt"));
        let shared = window.local.shared.as_ref().unwrap();
        let sessions = shared.profile().call(|registry| registry.page(None));
        let labels: Vec<_> = sessions.unwrap().iter().map(|row| row.label()).collect();
        assert!(
            !labels.iter().any(|label| label.starts_with("Rec")),
            "{typed:?}: {labels:?}"
        );
    }
}

/// C14, C4: one of them saves or discards the edits, or closes the tab. The other
/// follows, and nothing comes back.
#[test]
fn a_window_follows_what_becomes_of_the_edits() {
    for what in ["save", "close", "quit"] {
        for is_waiting in [true, false] {
            let place = Place::new();
            let mut first = place.edited_again("a.txt");
            let mut second = first.beside(&place, "a.txt");
            assert_eq!(second.text("a.txt"), "my file\n");
            second.back_up();
            let mut text = "file\n";
            match what {
                "save" => {
                    assert_eq!(first.save(), SaveResult::Saved);
                    text = "my file\n";
                    first.kill();
                }
                "close" => {
                    first.close("a.txt", Discard).unwrap();
                    first.kill();
                }
                _ => first.quit(&[("a.txt", Discard)]),
            }
            if is_waiting {
                second.wait();
                if what == "close" {
                    assert_eq!(second.labels(), [""; 0]);
                } else {
                    second.until("it does not follow", |window| !window.is_modified("a.txt"));
                    second.settle();
                    assert_eq!(second.text("a.txt"), text);
                }
                second.back_up();
            }
            second.kill();
            assert_eq!(
                place.after_start("a.txt"),
                saved(text),
                "{what}, {is_waiting}"
            );
            assert_eq!(place.read("a.txt"), text);
            place.is_clean();
        }
    }
}

/// C12: a tab in which the user has just begun to type can not be closed in another
/// window.
#[test]
fn another_window_cannot_close_what_was_just_typed() {
    let place = Place::new();
    place.write("a.txt", "file\n");
    let mut first = place.start(&["a.txt"]);
    let mut second = first.beside(&place, "a.txt");
    second.act(Action::Insert("my ".into()));
    let said = first.close("a.txt", Discard).unwrap_err();
    assert!(matches!(said, Said::Fails(_)), "{said:?}");
    second.back_up();
    second.kill();
    first.wait();
    first.until("not taken over", |window| window.is_modified("a.txt"));
    assert_eq!(first.text("a.txt"), "my file\n");
}

/// Two windows with changes of their own to the same file, the second with the newer
/// ones.
fn both_edited(place: &Place) -> (Window, Window) {
    let first = place.edited("a.txt");
    let mut second = first.beside(place, "a.txt");
    second.edit("a.txt", "her ");
    // The times of the backups tell which is newer.
    thread::sleep(Duration::from_millis(5));
    second.back_up();
    (first, second)
}

/// A start asks for a file whose tab the session loads already. The tab is loaded once:
/// the second time it would get the text of the file, with the edits given up.
#[test]
fn edits_stay_when_their_file_is_opened_again() {
    let place = Place::new();
    place.write("a.txt", "file\n");
    place.write("b.txt", "");
    let mut window = place.start(&["b.txt", "a.txt"]);
    window.edit("a.txt", "my ");
    window.back_up();
    window.kill();
    let mut window = place.start(&[]);
    let session = window.with_kept("a.txt");
    window.act(Action::SelectSession(session));
    assert_eq!(window.local.tab.screen.tab, Some(window.tab("b.txt")));
    window.settle();
    window.local.need(window.tab("a.txt")).unwrap();
    assert!(window.local.poll_opens().unwrap());
    assert!(window.local.opening.is_some(), "it is loaded already");
    for _ in 0..2 {
        let path = place.path("a.txt");
        window.local.open_and_switch(&path).unwrap();
        window.until("still loading", |window| {
            !window.local.settling(window.tab("a.txt"))
        });
        assert_eq!(window.text("a.txt"), "my file\n");
    }
    window.edit("a.txt", "all ");
    window.back_up();
    window.kill();
    assert_eq!(place.after_start("a.txt"), unsaved("my all file\n"));
}

/// A window shows edits that came back from a crash, and another one gives their tab a
/// new file with Save As. The tab has the edits also then.
#[test]
fn edits_stay_when_their_tab_gets_another_file() {
    let place = Place::new();
    let (first, mut second) = both_edited(&place);
    first.kill();
    second.wait();
    let mut third = second.beside(&place, "a.txt");
    assert_eq!(third.text("a.txt"), "my file\n");
    let path = place.path("b.txt");
    second.act(Action::Save(Some(path)));
    assert_eq!(second.saved(), SaveResult::Saved);
    assert_eq!(place.read("b.txt"), "her file\n");

    third.until("no new file", |window| {
        window.labels() == ["b.txt"] && !window.local.settling(window.tab("b.txt"))
    });
    third.wait();
    assert_eq!(third.text("b.txt"), "my file\n");
    third.edit("b.txt", "all ");
    third.back_up();
    second.kill();
    third.kill();
    let mut window = place.start(&[]);
    let session = window.with_kept("b.txt");
    window.act(Action::SelectSession(session));
    assert_eq!(window.text("b.txt"), "my all file\n");
}

/// C13: of two texts for one file the newer comes into the tab, and the older one
/// into a session of its own. Each ends by itself.
#[test]
fn a_second_text_gets_its_own_session() {
    for discards in [true, false] {
        let place = Place::new();
        let (first, second) = both_edited(&place);
        first.kill();
        second.kill();

        let mut window = place.start(&["a.txt"]);
        let apart = "Other unsaved edits to a.txt are in the session Recovered edits";
        assert_eq!(window.notices, [apart]);
        assert_eq!(window.message(), "Restored your unsaved edits to a.txt");
        assert_eq!(window.text("a.txt"), "her file\n");
        let session = window.session("Recovered edits");
        window.act(Action::SelectSession(session));
        assert_eq!(window.text("a.txt"), "my file\n");
        let text = if discards {
            window.close("a.txt", Discard).unwrap();
            "file\n"
        } else {
            window.close("a.txt", Save).unwrap();
            "my file\n"
        };
        window.back_up();
        window.kill();
        assert_eq!(place.read("a.txt"), text);
        assert_eq!(place.start(&[]).left_of("Recovered edits"), [""; 0]);

        let mut window = place.start(&["a.txt"]);
        if !discards {
            // The file has another text by now, so this starts a new session.
            let told = window.notices.join("\n");
            assert!(
                told.starts_with("Unsaved edits to a.txt are in the session "),
                "{told}"
            );
            return;
        }
        assert_eq!(window.text("a.txt"), "her file\n");
        window.quit(&[("a.txt", Discard)]);
        assert_eq!(place.after_start("a.txt"), saved("file\n"));
        place.is_clean();
    }
}

/// C15: the text in the working files is damaged. The tab shows its file and says so,
/// and nothing is removed.
#[test]
fn damaged_edits_are_left_where_they_are() {
    let place = Place::new();
    place.edited("a.txt").kill();
    let mut texts = Vec::new();
    for instance in fs::read_dir(place.profile().join("instances")).unwrap() {
        let Ok(folders) = fs::read_dir(instance.unwrap().path().join("work")) else {
            continue;
        };
        texts.extend(folders.map(|folder| folder.unwrap().path().join("tree")));
    }
    texts.retain(|tree| tree.exists());
    assert_eq!(texts.len(), 1);
    fs::write(&texts[0], b"").unwrap();
    for _ in 0..2 {
        let mut window = place.start(&[]);
        let session = window.with_kept("a.txt");
        window.act(Action::SelectSession(session));
        assert_eq!(window.text("a.txt"), "file\n");
        assert_eq!(
            window.message(),
            "The unsaved edits to a.txt could not be read and were left in the profile"
        );
        window.kill();
        assert!(texts[0].exists());
    }
}

/// C15: a part of the list is damaged. The edits that could be read are in the same
/// folder as the others until they are saved, so nobody is told to delete it.
#[test]
fn a_folder_with_restored_edits_is_not_to_be_deleted() {
    for is_other_there in [true, false] {
        let place = Place::new();
        let mut window = place.edited("a.txt");
        let list = |place: &Place| {
            let instances = fs::read_dir(place.profile().join("instances")).unwrap();
            let lists = instances.map(|instance| instance.unwrap().path().join("backup"));
            let lists: Vec<_> = lists.filter(|list| list.exists()).collect();
            <[PathBuf; 1]>::try_from(lists).unwrap()
        };
        let [path] = list(&place);
        let first = fs::metadata(&path).unwrap().len() as usize;
        window.edit("a.txt", "own ");
        window.back_up();
        let second = fs::metadata(&path).unwrap().len() as usize;
        if is_other_there {
            place.write("b.txt", "other\n");
            window.act(Action::Open("b.txt".into()));
            window.edit("b.txt", "my ");
            window.back_up();
        }
        window.kill();
        let mut bytes = fs::read(&path).unwrap();
        bytes[first - 1] ^= 1;
        bytes[second - 1] ^= 1;
        fs::write(&path, &bytes).unwrap();

        let mut window = place.start(&[]);
        window.until("no notice", |window| !window.notices.is_empty());
        let message = window.notices.join("\n");
        assert!(message.contains("could not be read"), "{message}");
        let folder = path.parent().unwrap().to_str().unwrap();
        assert!(message.contains(folder), "{message}");
        let is_to_go = message.contains("you can delete");
        assert_eq!(is_to_go, !is_other_there, "{message}");
        assert_eq!(message.contains("Do not delete it"), is_other_there);
        if is_other_there {
            let session = window.with_kept("b.txt");
            window.act(Action::SelectSession(session));
            assert_eq!(window.text("b.txt"), "my other\n");
        }
        window.kill();
    }
}

/// C9: the disk has the working files before the note about them, and the note before
/// anybody counts on it. An end is written before the row changes, and a new list has
/// its name only when all is in it.
#[test]
fn the_disk_gets_everything_in_its_order() {
    let place = Place::new();
    place.write("a.txt", "file\n");
    let mut window = place.start(&["a.txt"]);
    let done = |window: &Window| {
        window.profile.set(|state| {
            state
                .done
                .retain(|point| format!("{point:?}").starts_with(['B', 'J']))
        });
        std::mem::take(&mut window.profile.state.lock().unwrap().done)
    };
    done(&window);
    window.edit("a.txt", "my ");
    window.back_up();
    let new = [
        IoPoint::BackupFiles,
        IoPoint::BackupWrite,
        IoPoint::BackupSync,
        IoPoint::BackupNames,
    ];
    let first = done(&window);
    assert!(first.ends_with(&new), "{first:?}");
    window.edit("a.txt", "own ");
    window.back_up();
    assert_eq!(done(&window), new[..3]);

    window.close("a.txt", Discard).unwrap();
    let closed = done(&window);
    let at = |point| closed.iter().position(|done| *done == point);
    let (ended, row) = (at(IoPoint::BackupSync), at(IoPoint::JournalWrite));
    assert!(ended.is_some() && ended < row, "{closed:?}");
}

/// Only the user ends a backup. The history of a tab that sleeps is damaged, which its
/// backup does not need, so the tab is opened from that.
#[test]
fn a_tab_whose_history_is_lost_comes_back_from_its_backup() {
    for is_damaged in [false, true] {
        let place = Place::new();
        let names: Vec<_> = (0..20).map(|number| format!("{number}.txt")).collect();
        for name in &names {
            place.write(name, "word\n");
        }
        let names: Vec<_> = names.iter().map(String::as_str).collect();
        let mut window = place.start(&names);
        for operation in [Operation::First, Operation::ReplaceAll] {
            window.act(replace_all("word", "text", operation));
            window.until("nothing replaced", |window| !window.local.search.busy());
        }
        window.back_up();
        let rest = |window: &Window, name: &str| {
            let tab = window.tab(name);
            window.local.state(tab).unwrap().rest
        };
        let mut asleep = names
            .iter()
            .filter(|name| rest(&window, name) == Rest::Asleep);
        let (first, second) = (asleep.next().unwrap(), asleep.next().unwrap());
        for folder in fs::read_dir(window.local.shared.as_ref().unwrap().work()).unwrap() {
            let folder = folder.unwrap().path();
            // Only what sleeps has that.
            if folder.join("view").exists() {
                fs::write(folder.join("history"), "").unwrap();
                if is_damaged {
                    fs::write(folder.join("text"), "").unwrap();
                }
            }
        }
        window.may_fail = true;
        let tab = window.tab(first);
        let _ = window.local.switch_tab(tab);
        if is_damaged {
            window.until("no message", |window| {
                window
                    .message()
                    .ends_with(&Error::WorkingCopyLost.to_string())
            });
            continue;
        }
        window.until("not loaded", |window| {
            window.local.tab.screen.document.is_some()
        });
        assert_eq!(window.text(first), "text\n");
        assert!(window.is_modified(first));
        assert_eq!(
            window.message(),
            format!("Restored your unsaved edits to {first}")
        );
        window.edit(first, "more ");
        window.back_up();
        // Another one is still asleep, and is lost too.
        assert_eq!(rest(&window, second), Rest::Asleep);
        window.kill();
        assert_eq!(place.after_start(first), unsaved("more text\n"));
        assert_eq!(place.after_start(second), unsaved("text\n"));
    }
}

/// C16: a backup that fails is told once for each reason, and tried again.
#[test]
fn a_failing_backup_is_told_until_it_works() {
    let place = Place::new();
    place.write("a.txt", "file\n");
    let mut window = place.start(&["a.txt"]);
    let failure = "Unsaved edits are not backed up: No space left on device";
    for point in [
        IoPoint::BackupFiles,
        IoPoint::BackupWrite,
        IoPoint::BackupSync,
    ] {
        window.profile.fail(point);
        window.act(Action::Insert("x".into()));
        window.until("not told", |window| window.message() == failure);
        window.local.publish();
        let tab = window.tab("a.txt");
        let tabs = window.local.tab.screen.tabs.clone();
        let listed = tabs.iter().find(|listed| listed.id == tab).unwrap();
        assert!(format!("{listed:?}").contains(failure), "{listed:?}");

        // The same reason is no news.
        window.local.tab.screen.message = "Something else".into();
        for _ in 0..100 {
            window.step();
        }
        assert_eq!(window.message(), "Something else");
        window.local.tab.screen.message = failure.into();
        window.profile.fail(None);
        window.until("not backed up", |window| window.message() == READY);
        window.back_up();
    }
    window.kill();
    assert_eq!(place.after_start("a.txt"), unsaved("xxxfile\n"));
}

/// C17: what the user decides while a backup is under way comes after it.
#[test]
fn a_decision_comes_after_a_backup_that_is_under_way() {
    for what in ["close", "save", "undo"] {
        let place = Place::new();
        place.write("a.txt", "file\n");
        let mut window = place.start(&["a.txt"]);
        window.profile.hold(IoPoint::BackupFiles);
        window.edit("a.txt", "my ");
        window.until("no backup", |window| window.profile.is_held());
        match what {
            "close" => window.close("a.txt", Discard).unwrap(),
            "save" => {
                window.profile.release();
                assert_eq!(window.save(), SaveResult::Saved);
            }
            _ => window.command(Command::Undo),
        }
        window.profile.release();
        window.back_up();
        window.kill();
        let text = if what == "save" {
            "my file\n"
        } else {
            "file\n"
        };
        assert_eq!(place.after_start("a.txt"), saved(text), "{what}");
        place.is_clean();
    }
}

/// C21: nobody else can read what a crash has left.
#[test]
fn what_is_left_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let place = Place::new();
    place.edited("a.txt").kill();
    let mut folders = vec![place.profile()];
    let mut files = 0;
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let about = entry.metadata().unwrap();
            let mode = about.permissions().mode() & 0o777;
            let expected = if about.is_dir() { 0o700 } else { 0o600 };
            assert_eq!(mode, expected, "{:?}", entry.path());
            if about.is_dir() {
                folders.push(entry.path());
            }
            files += 1;
        }
    }
    assert!(files > 8);
}

/// C23: Find and Replace All see the text with the edits in tabs that nobody has
/// shown yet, and Save All saves it.
#[test]
fn a_tab_that_was_not_shown_is_searched_and_saved_with_its_edits() {
    let place = Place::new();
    let mut window = place.edited("a.txt");
    place.write("b.txt", "file\n");
    window.local.open_and_switch(&place.path("b.txt")).unwrap();
    window.edit("b.txt", "my ");
    window.back_up();
    window.kill();

    let mut window = place.start(&["b.txt"]);
    window.act(replace_all("my", "our", Operation::First));
    window.until("not searched", |window| !window.local.search.busy());
    assert_eq!(window.local.search.status.rows.count, 2);
    window.act(replace_all("my", "our", Operation::ReplaceAll));
    window.until("not replaced", |window| !window.local.search.busy());
    for name in ["a.txt", "b.txt"] {
        assert_eq!(window.text(name), "our file\n");
        assert_eq!(place.read(name), "file\n");
    }
    window.back_up();
    window.kill();

    let mut window = place.start(&["b.txt"]);
    window.act(Action::SaveAll);
    window.until("not saved", |window| window.local.save_all.is_empty());
    for name in ["a.txt", "b.txt"] {
        assert_eq!(place.read(name), "our file\n");
        assert!(!window.is_modified(name));
    }
    window.quit(&[]);
    place.is_clean();
}

/// C23: a file with kept edits is one with unsaved edits for Delete.
#[test]
fn delete_asks_about_kept_edits() {
    let place = Place::new();
    fs::create_dir(place.path("folder")).unwrap();
    place.edited("folder/a.txt").kill();
    let mut window = place.start_with(Startup {
        folder: Some(place.path("folder")),
        ..Startup::default()
    });
    let mut request = crate::editor::shared::delete::tests::request(
        &place.path("folder/a.txt"),
        &place.path("folder"),
        None,
    );
    let DeleteReply::Unsaved(files) = window.delete(request.clone()) else {
        panic!("not asked");
    };
    assert_eq!(files.len(), 1);
    request.confirmed = Some(files.into_iter().map(|file| file.path).collect());
    let reply = window.delete(request);
    assert!(!matches!(
        reply,
        DeleteReply::Unsaved(_) | DeleteReply::Refused(_)
    ));
}

/// C24: the same command as before the crash shows the session of before.
#[test]
fn the_same_command_shows_the_session_with_the_edits() {
    let place = Place::new();
    fs::create_dir(place.path("folder")).unwrap();
    place.write("a.txt", "file\n");
    place.write("b.txt", "file\n");
    place.write("folder/a.txt", "file\n");
    let start = |names: &[&str]| match names {
        ["folder"] => place.start_with(Startup {
            folder: Some(place.path("folder")),
            ..Startup::default()
        }),
        names => place.start(names),
    };
    for (names, labels) in [
        (&["a.txt"][..], &["a.txt"][..]),
        (&["a.txt", "b.txt"], &["a.txt", "b.txt"]),
        (&["folder"], &["a.txt"]),
    ] {
        let mut window = start(names);
        let session = window.local.session_scope();
        if names == ["folder"] {
            window
                .local
                .open_and_switch(&place.path("folder/a.txt"))
                .unwrap();
        }
        window.edit("a.txt", "my ");
        window.back_up();
        window.kill();

        let mut window = start(names);
        assert_eq!(window.local.session_scope(), session, "{names:?}");
        assert_eq!(window.labels(), labels);
        assert_eq!(window.local.tab.screen.tab, Some(window.tab("a.txt")));
        assert_eq!(window.text("a.txt"), "my file\n");
        assert_eq!(window.notices, [""; 0]);
        window.close("a.txt", Discard).unwrap();
        window.quit(&[]);

        // Without edits it is a new one.
        let window = start(names);
        assert_ne!(window.local.session_scope(), session, "{names:?}");
        assert_eq!(window.notices, [""; 0]);
        window.quit(&[]);
    }
}

/// C24: what the user wants beside the file needs a new session, which says where the
/// edits are.
#[test]
fn another_start_says_where_the_edits_are() {
    let place = Place::new();
    let mut window = place.edited("a.txt");
    let session = window.local.session_scope();
    window.act(Action::RenameSession(session.unwrap(), None, "docs".into()));
    window.kill();
    let (source, _writer) = std::io::pipe().unwrap();
    let mut window = place.start_with(Startup {
        paths: vec!["a.txt".into()],
        source: Some(crate::stream::Source::Stdin(fs::File::from(
            std::os::fd::OwnedFd::from(source),
        ))),
        ..Startup::default()
    });
    assert_ne!(window.local.session_scope(), session);
    let told = "Restored your unsaved edits to a.txt in the session docs";
    assert_eq!(window.notices, [told]);
    assert_eq!(window.text("a.txt"), "file\n");
    window.kill();

    place.write("a.txt", "other\n");
    let mut window = place.start(&["a.txt"]);
    assert_ne!(window.local.session_scope(), session);
    let told = "Unsaved edits to a.txt are in the session docs";
    assert_eq!(window.notices, [told]);
    assert_eq!(window.text("a.txt"), "other\n");
}

impl Place {
    /// The editor as the program has it, whose backups do not come during a test.
    fn editor(&self, startup: Startup) -> Editor {
        self.editor_with(startup, Options::default().interval * 1000, None)
    }

    fn editor_with(
        &self,
        startup: Startup,
        interval: Duration,
        profile: Option<Arc<Disk>>,
    ) -> Editor {
        crate::provide_descriptor_headroom();
        let options = Options {
            root: self.profile(),
            interval,
            faults: profile.map(|disk| disk as Arc<dyn FaultInjector>),
            ..Options::default()
        };
        let mut editor = Editor::new(
            self.root.path().to_owned(),
            startup,
            crate::recovery::Startup::Profile(options),
            None,
            None,
            crate::working_folder::WorkingFolder::default(),
        )
        .unwrap();
        shown(&mut editor, |screen| {
            !screen.loading && screen.document.is_some()
        });
        editor
    }
}

/// Wait until the editor shows this.
#[track_caller]
fn shown(editor: &mut Editor, mut is_done: impl FnMut(&Screen) -> bool) -> Screen {
    let deadline = crate::test_support::deadline();
    loop {
        if let Some(screen) = editor.screen()
            && is_done(&screen)
        {
            return screen;
        }
        while editor.events.try_recv().is_ok() {}
        assert!(Instant::now() < deadline, "not shown");
        thread::sleep(Duration::from_millis(1));
    }
}

/// End the editor as when the terminal is gone. The program waits two seconds for that;
/// a busy computer may need longer here.
#[track_caller]
fn leave(editor: Editor) {
    let (worker, is_backed_up) = editor.leave().wait(crate::test_support::timeout());
    assert!(is_backed_up);
    worker.unwrap().join().unwrap();
}

/// C8: what the editor has accepted is backed up before it ends, long before the time
/// for a backup: typed text, a paste, and the text of a tab without a file.
#[test]
fn the_end_of_the_terminal_takes_nothing() {
    let place = Place::new();
    place.write("a.txt", "file\n");
    let mut editor = place.editor(Startup {
        paths: vec!["a.txt".into()],
        ..Startup::default()
    });
    for text in ["my ", "own "] {
        assert!(editor.submit(Action::Insert(text.into())));
    }
    let long = "0123456789\n".repeat(100_000);
    let mut spool = crate::spool::Spool::temporary();
    spool.append(long.as_bytes()).unwrap();
    assert!(editor.submit(Action::Paste(Arc::new(spool))));
    assert!(editor.submit(Action::Insert("end ".into())));
    assert!(editor.submit(Action::New));
    assert!(editor.submit(Action::Insert("a note".into())));
    leave(editor);
    assert_eq!(place.read("a.txt"), "file\n");

    let mut window = place.start(&["a.txt"]);
    assert_eq!(window.text("a.txt"), format!("my own {long}end file\n"));
    let labels = window.labels();
    let note = labels.iter().find(|label| *label != "a.txt").unwrap();
    assert_eq!(window.text(note), "a note");
}

/// C8: the same while Stdin is read, which nobody can wait for.
#[test]
fn the_end_of_the_terminal_takes_nothing_beside_a_stream() {
    let place = Place::new();
    place.write("a.txt", "file\n");
    let (source, _writer) = std::io::pipe().unwrap();
    let source = fs::File::from(std::os::fd::OwnedFd::from(source));
    let mut editor = place.editor(Startup {
        paths: vec!["a.txt".into()],
        source: Some(crate::stream::Source::Stdin(source)),
        ..Startup::default()
    });
    let screen = shown(&mut editor, |screen| {
        let mut tabs = screen.tabs.iter();
        tabs.any(|tab| &*tab.label == "a.txt")
    });
    let mut tabs = screen.tabs.iter();
    let tab = tabs.find(|tab| &*tab.label == "a.txt").unwrap().id;
    assert!(editor.submit(Action::Switch(tab)));
    shown(&mut editor, |screen| {
        screen.tab == Some(tab) && !screen.loading
    });
    assert!(editor.submit(Action::Insert("my ".into())));
    leave(editor);
    assert_eq!(place.after_start("a.txt"), unsaved("my file\n"));
}

/// C8: the same with many tabs, most of them asleep.
#[test]
fn the_end_of_the_terminal_takes_nothing_from_many_tabs() {
    let place = Place::new();
    let names: Vec<_> = (0..200).map(|number| format!("{number}.txt")).collect();
    for name in &names {
        place.write(name, "word\n");
    }
    let mut editor = place.editor(Startup {
        paths: names.iter().map(PathBuf::from).collect(),
        ..Startup::default()
    });
    for operation in [Operation::First, Operation::ReplaceAll] {
        assert!(editor.submit(replace_all("word", "text", operation)));
        shown(&mut editor, |screen| {
            let is_done = screen.tabs.iter().all(|tab| tab.modified);
            is_done || operation == Operation::First && screen.search.current.is_some()
        });
    }
    let wait = crate::test_support::timeout();
    let (worker, is_backed_up) = editor.leave().wait(wait);
    assert!(is_backed_up);
    worker.unwrap().join().unwrap();

    let window = place.start(&["0.txt"]);
    let told = "Restored your unsaved edits to 0.txt and 199 other files";
    assert_eq!(window.message(), told);
}

/// C8: the disk hangs. ede ends after its time is over, and the backup before that is
/// there.
#[test]
fn a_disk_that_hangs_does_not_hold_the_end_up() {
    let place = Place::new();
    place.write("a.txt", "file\n");
    let disk = Arc::<Disk>::default();
    let startup = Startup {
        paths: vec!["a.txt".into()],
        ..Startup::default()
    };
    let mut editor = place.editor_with(startup, INTERVAL, Some(disk.clone()));
    assert!(editor.submit(Action::Insert("my ".into())));
    shown(&mut editor, |_| place.left().0 == 1);
    disk.hold(IoPoint::BackupWrite);
    assert!(editor.submit(Action::Insert("last ".into())));
    let started = Instant::now();
    let (worker, is_backed_up) = editor.leave().wait(Duration::from_millis(300));
    assert!(!is_backed_up);
    assert!(started.elapsed() < Duration::from_secs(2));
    // The process ends here, and what it still wanted to do does not happen.
    disk.set(|state| state.is_dead = true);
    if let Some(worker) = worker {
        worker.join().unwrap();
    }
    let (text, is_unsaved) = place.after_start("a.txt");
    assert!(is_unsaved);
    assert_eq!(text, "my file\n");
}

/// C8: after a Quit nothing is left, and nothing is backed up any more.
#[test]
fn a_quit_leaves_nothing() {
    let place = Place::new();
    place.write("a.txt", "file\n");
    let mut editor = place.editor(Startup {
        paths: vec!["a.txt".into()],
        ..Startup::default()
    });
    assert!(editor.submit(Action::Insert("my ".into())));
    for action in [
        Action::Guard(After::Quit),
        Action::Discard(After::Quit, None),
        Action::FinishQuit,
    ] {
        assert!(editor.submit(action));
        let deadline = crate::test_support::deadline();
        while editor.events.try_recv().is_err() {
            assert!(Instant::now() < deadline, "no answer");
            thread::sleep(Duration::from_millis(1));
        }
    }
    leave(editor);
    assert_eq!(place.left(), (0, 0));
    assert_eq!(place.after_start("a.txt"), saved("file\n"));
}
