//! Unsaved edits after an ede that was killed, in windows on files of this computer.

use super::*;
use crate::{
    command::Command,
    document::{FaultInjector, IoPoint},
    editor::{
        search::{Operation, SearchRequest},
        shared::{CloseChoice, CloseCommand, CloseSummary, Shared},
        tests::{contents, empty_coordinator},
    },
    recovery::{Options, catalog::registry::Registry},
    search::Query,
    stream::Startup,
};
use std::{
    fs,
    sync::{Condvar, Mutex},
};

/// How often the windows here back up.
const INTERVAL: Duration = Duration::from_millis(20);

/// A profile, and a folder with files for its windows.
struct Place {
    root: tempfile::TempDir,
}

/// The disk of one window: it can refuse something, or keep somebody waiting.
#[derive(Debug, Default)]
struct Disk {
    state: Mutex<DiskState>,
    changed: Condvar,
}

#[derive(Debug, Default)]
struct DiskState {
    fails: Option<IoPoint>,
    holds: Option<IoPoint>,
    /// Somebody waits there.
    is_held: bool,
    /// The window was killed.
    is_dead: bool,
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
    fn hold(&self, point: IoPoint) {
        self.set(|state| state.holds = Some(point));
    }

    fn release(&self) {
        self.set(|state| state.holds = None);
    }

    fn is_held(&self) -> bool {
        self.state.lock().unwrap().is_held
    }
}

impl FaultInjector for Disk {
    fn check(&self, point: IoPoint) -> io::Result<()> {
        let mut state = self.state.lock().unwrap();
        while state.holds == Some(point) && !state.is_dead {
            state.is_held = true;
            state = self.changed.wait(state).unwrap();
        }
        state.is_held = false;
        match state.is_dead || state.fails == Some(point) {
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
    /// The number of its latest question.
    sequence: u64,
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
        let (events, inbox) = mpsc::sync_channel(1 << 16);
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
            sequence: 0,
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

impl Window {
    fn act(&mut self, action: Action) {
        if let Err(error) = self.local.action(action) {
            self.local.report_failure(Subject::Session, &error);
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
                Event::Failure(text) => panic!("{text}"),
                _ => {}
            }
        }
    }

    #[track_caller]
    fn until(&mut self, what: &str, mut is_done: impl FnMut(&mut Self) -> bool) {
        let deadline = crate::test_support::deadline();
        while !is_done(self) {
            assert!(Instant::now() < deadline, "{what}: {}", self.message());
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

    fn is_modified(&self, label: &str) -> bool {
        self.local.state(self.tab(label)).unwrap().screen.modified
    }

    /// Wait until the disk has all that there is to back up.
    #[track_caller]
    fn back_up(&mut self) {
        self.local.backups.hurry();
        self.step();
        self.until("no backup", |window| {
            let backups = &window.local.backups;
            backups.queue.is_empty()
                && backups.notes.is_empty()
                && !backups.is_busy
                && backups.rows.values().all(|backed| backed.is_there)
        });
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
        let shared = self.local.shared.as_ref().unwrap();
        let end = |registry: &mut Registry| {
            registry.seem_dead();
            Ok(())
        };
        shared.profile().call(end).unwrap();
        // What its threads still do comes to nothing.
        self.profile.set(|state| state.is_dead = true);
        self.files.set(|state| state.is_dead = true);
        std::mem::forget(self);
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
                (Said::Asks(after), Answer::Discard) => self.ask(Action::Discard(after, None)),
                (Said::Asks(after), Answer::Save) => self.ask(Action::SaveGuard(after, None)),
                (Said::Asks(after), Answer::Keep) => self.ask(Action::KeepEdits(after)),
                (Said::AsksAboutKept(after), Answer::Discard) => {
                    self.ask(Action::DiscardKept(after))
                }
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
                    Event::RemoveFailed(_, text) | Event::Failure(text) => {
                        return Err(Said::Fails(text));
                    }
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

    fn command(&mut self, command: Command) {
        self.act(Action::Command(command));
    }
}

/// What the interface hears about a question.
#[derive(Debug)]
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
    Keep,
}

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
                assert!(
                    matches!(result, SaveResult::Conflict(_)),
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
