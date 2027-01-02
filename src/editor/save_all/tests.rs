//! Save All in windows on files of this computer.

use super::*;
use crate::{
    editor::{
        search::{Operation, SearchRequest},
        shared::{
            CloseChoice, CloseCommand, MoveRequest, Shared,
            tests::{settle, window},
        },
        tests::{SaveGate, contents, coordinator_with_profile, stream},
    },
    recovery::Options,
    search::Query,
};
use std::{fs, os::unix::fs::MetadataExt, sync::mpsc::Receiver};

mod random;
mod taken_back;

/// A window on a profile, and a folder with files for it.
struct Desk {
    local: Coordinator,
    inbox: Receiver<Event>,
    root: tempfile::TempDir,
    /// The most tabs that were awake while a Save All went on.
    awake: usize,
}

impl Desk {
    fn new() -> Self {
        Self::with(window)
    }

    /// A window whose files are written through `faults`.
    fn gated(faults: Arc<SaveGate>) -> Self {
        Self::with(|options| {
            let open = OpenOptions {
                faults: Some(faults),
                ..OpenOptions::default()
            };
            let mut local = coordinator_with_profile(open, None);
            local.shared = Some(Shared::new(options.clone()).unwrap());
            local.attach_startup(false, None).unwrap();
            local
        })
    }

    fn with(open: impl FnOnce(&Options) -> Coordinator) -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut local = open(&Options {
            root: root.path().join("state"),
            ..Options::default()
        });
        let (events, inbox) = mpsc::sync_channel(1 << 16);
        local.events = events;
        Self {
            local,
            inbox,
            root,
            awake: 0,
        }
    }

    fn act(&mut self, action: Action) {
        if let Err(error) = self.local.action(action) {
            self.local.report_failure(Subject::Session, &error);
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap()
    }

    /// Open these files, each with its name as text.
    fn open(&mut self, names: &[&str]) {
        for name in names {
            let path = self.path(name);
            fs::write(&path, name).unwrap();
            self.local.open_and_switch(&path).unwrap();
            settle(&mut self.local, |local| !local.tab.screen.loading);
        }
    }

    #[track_caller]
    fn tab(&self, label: &str) -> TabId {
        let scope = self.local.session_scope();
        let mut tabs = self.local.tabs.iter().filter(|tab| tab.scope == scope);
        let tab = tabs.find(|tab| &*tab.label == label);
        tab.unwrap_or_else(|| panic!("no tab {label}")).id
    }

    #[track_caller]
    fn show(&mut self, label: &str) {
        self.local.switch_tab(self.tab(label)).unwrap();
        settle(&mut self.local, |local| !local.tab.screen.loading);
    }

    /// Type `text` at the start of this tab.
    #[track_caller]
    fn edit(&mut self, label: &str, text: &str) {
        self.show(label);
        self.act(Action::Insert(text.into()));
    }

    /// Type into a new tab. Returns its label.
    fn note(&mut self, text: &str) -> String {
        self.act(Action::New);
        self.act(Action::Insert(text.into()));
        let id = self.local.tab.screen.tab.unwrap();
        self.local.tabs.with_id(id).unwrap().label.to_string()
    }

    fn is_modified(&self, label: &str) -> bool {
        self.local.state(self.tab(label)).unwrap().screen.modified
    }

    /// One look at everything that goes on.
    fn step(&mut self) {
        self.local.poll_background();
        if !self.local.save_all.is_empty() {
            self.awake = self.awake.max(self.local.awake.len());
        }
        thread::sleep(Duration::from_micros(200));
    }

    #[track_caller]
    fn until(&mut self, what: &str, mut is_done: impl FnMut(&mut Self) -> bool) {
        let deadline = crate::test_support::deadline();
        while !is_done(self) {
            assert!(Instant::now() < deadline, "{what}");
            self.step();
        }
    }

    /// Wait for the end of Save All. Returns what came of it.
    #[track_caller]
    fn report(&mut self) -> Arc<SaveAllReport> {
        let mut found = None;
        self.until("Save All did not end", |desk| {
            for event in desk.inbox.try_iter() {
                match event {
                    Event::SavedAll(None, report) => found = Some(report),
                    Event::Saved(tab, ..) => panic!("told about {tab:?} alone"),
                    _ => {}
                }
            }
            found.is_some()
        });
        assert!(self.local.save_all.is_empty());
        found.unwrap()
    }

    /// Start a Save All, until it writes the first file.
    #[track_caller]
    fn start(&mut self, gate: &SaveGate) {
        self.act(Action::SaveAll);
        self.is_writing(gate);
    }

    #[track_caller]
    fn is_writing(&mut self, gate: &SaveGate) {
        self.until("no save began", |desk| desk.local.saving.is_some());
        gate.wait_until_blocked();
    }

    #[track_caller]
    fn save_all(&mut self) -> Arc<SaveAllReport> {
        self.inbox.try_iter().for_each(drop);
        self.act(Action::SaveAll);
        self.report()
    }

    /// Ask as the interface does: about one tab after the other. Returns the
    /// tab of the next question and how many files it could settle, or nothing
    /// when all is decided.
    #[track_caller]
    fn asked(&mut self, sequence: u64) -> Asked {
        let mut asked = None;
        let mut offer = None;
        self.until("no answer to the question", |desk| {
            for event in desk.inbox.try_iter() {
                match event {
                    Event::Unsaved(at, _, unsaved) if at == sequence => offer = Some(unsaved),
                    Event::Guard(at, _, true) if at == sequence => {
                        asked = Some(Asked::Question(offer.take().and_then(|offer| {
                            let offers = offer.buttons.for_all && offer.files > 0;
                            offers.then_some(offer.files)
                        })));
                    }
                    Event::QuitTabs(at, _) | Event::Guard(at, _, false) | Event::Proceed(at, _)
                        if at == sequence =>
                    {
                        asked = Some(Asked::GoesOn);
                    }
                    Event::SavedAll(Some(at), report) if at == sequence => {
                        asked = Some(Asked::Stops(report));
                    }
                    Event::GuardSaveStopped(at) if at == sequence => asked = Some(Asked::LetGo),
                    _ => {}
                }
            }
            asked.is_some()
        });
        asked.unwrap()
    }

    #[track_caller]
    fn guard(&mut self, after: After, sequence: u64) -> Asked {
        self.inbox.try_iter().for_each(drop);
        self.local.active_sequence = sequence;
        self.act(Action::Guard(after));
        self.asked(sequence)
    }

    #[track_caller]
    fn answer(&mut self, action: Action, sequence: u64) -> Asked {
        self.local.active_sequence = sequence;
        self.act(action);
        self.asked(sequence)
    }
}

/// What the interface hears about a question.
#[derive(Debug, Eq, PartialEq)]
enum Asked {
    /// It is to be asked, with the number of files that it could settle at once.
    Question(Option<usize>),
    GoesOn,
    /// Not everything could be saved.
    Stops(Arc<SaveAllReport>),
    /// The question closes, and nothing goes on.
    LetGo,
}

pub(in crate::editor) fn labels(rows: &[NotSaved]) -> Vec<String> {
    let row = |row: &NotSaved| format!("{}: {}", row.name(), row.reason);
    rows.iter().map(row).collect()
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

/// C1: every tab with changes is saved, whether they were typed or replaced, and
/// nothing else is written.
#[test]
fn every_unsaved_tab_of_the_session_is_saved() {
    let mut desk = Desk::new();
    let home = desk.local.session_scope().unwrap();
    desk.act(Action::NewSession("Other".into()));
    let other = desk.local.session_scope().unwrap();
    desk.open(&["elsewhere"]);
    desk.edit("elsewhere", "typed ");
    desk.act(Action::SelectSession(home));
    desk.open(&["typed", "unchanged", "word one", "word two"]);
    desk.edit("typed", "typed ");
    for operation in [Operation::First, Operation::ReplaceAll] {
        desk.act(replace_all("word", "replaced", operation));
        desk.until("nothing replaced", |desk| !desk.local.search.busy());
    }
    let note = desk.note("note");
    let (_, _writer) = stream(&mut desk.local);
    desk.show("unchanged");
    let at = |desk: &Desk, name: &str| {
        let about = fs::metadata(desk.path(name)).unwrap();
        (about.ino(), about.mtime(), about.mtime_nsec())
    };
    let before = ["unchanged", "elsewhere"].map(|name| at(&desk, name));

    let report = desk.save_all();
    assert_eq!(report.saved, 3);
    assert_eq!(report.left, []);
    assert_eq!(
        labels(&report.unnamed),
        [format!("{note}: no file name yet")]
    );
    assert_eq!((report.stopped, &report.server), (None, &None));
    assert_eq!(report.session, Some(home));
    assert_eq!(report.label, "default");
    for (name, text) in [
        ("typed", "typed typed"),
        ("word one", "replaced one"),
        ("word two", "replaced two"),
        ("unchanged", "unchanged"),
        ("elsewhere", "elsewhere"),
    ] {
        assert_eq!(desk.read(name), text);
    }
    assert_eq!(
        ["unchanged", "elsewhere"].map(|name| at(&desk, name)),
        before
    );
    assert_eq!(desk.local.tab.screen.tab, Some(desk.tab("unchanged")));
    for name in ["typed", "word one", "word two"] {
        assert!(!desk.is_modified(name), "{name}");
    }
    assert!(desk.is_modified(&note));
    desk.act(Action::SelectSession(other));
    assert!(desk.is_modified("elsewhere"));

    let nothing = desk.save_all();
    assert_eq!(nothing.saved, 1);
    let nothing = desk.save_all();
    assert_eq!((nothing.saved, nothing.left.len()), (0, 0));
    assert_eq!(nothing.unnamed, []);
}

/// C2: tabs that sleep are saved with their text, and no more are awake for it
/// than usual. Undo works in them afterwards.
#[test]
fn sleeping_tabs_are_saved_one_after_the_other() {
    save_sleeping(60);
}

#[test]
#[ignore = "prints how long 2,000 tabs take"]
fn how_long_many_tabs_take() {
    save_sleeping(2_000);
}

fn save_sleeping(count: usize) {
    let mut desk = Desk::new();
    let names: Vec<_> = (0..count).map(|at| format!("file {at}")).collect();
    for name in &names {
        desk.open(&[name]);
        desk.act(Action::Insert("mine ".into()));
        desk.until("too many are awake", |desk| {
            desk.local.awake.len() <= desk.local.awake_limit
        });
    }
    let began = Instant::now();
    let report = desk.save_all();
    println!("{count} tabs were saved in {:?}", began.elapsed());
    assert_eq!((report.saved, report.left.len()), (count, 0));
    let limit = desk.local.awake_limit;
    assert!(desk.awake <= limit + 1, "{} of {limit}", desk.awake);
    for name in &names {
        assert_eq!(desk.read(name), format!("mine {name}"));
    }
    desk.show("file 3");
    desk.act(Action::Command(crate::command::Command::Undo));
    assert_eq!(contents(&mut desk.local), "file 3");
}

/// C3: what needs a choice stays as it is and is listed with the reason.
#[test]
fn what_cannot_be_saved_is_listed() {
    let mut desk = Desk::new();
    let names = ["changed", "fine", "gone", "folder"];
    desk.open(&names);
    for name in names {
        desk.edit(name, "mine ");
    }
    fs::write(desk.path("changed"), "theirs").unwrap();
    fs::remove_file(desk.path("gone")).unwrap();
    fs::remove_file(desk.path("folder")).unwrap();
    fs::create_dir(desk.path("folder")).unwrap();
    let note = desk.note("note");

    let report = desk.save_all();
    assert_eq!(report.saved, 1);
    let expected = [
        "changed: changed on disk",
        "gone: gone from disk",
        "folder: changed on disk",
    ];
    assert_eq!(labels(&report.left), expected);
    assert_eq!(
        labels(&report.unnamed),
        [format!("{note}: no file name yet")]
    );
    assert_eq!(desk.read("changed"), "theirs");
    assert_eq!(desk.read("fine"), "mine fine");
    assert!(!desk.path("gone").exists());
    for name in ["changed", "gone", "folder"] {
        assert!(desk.is_modified(name), "{name}");
        desk.show(name);
        assert_eq!(contents(&mut desk.local), format!("mine {name}"));
    }
}

/// C3: an error is told in short, without what a save says about it.
#[test]
fn a_save_that_fails_is_listed_with_its_error() {
    use std::os::unix::fs::PermissionsExt;
    let gate = SaveGate::fail_publication();
    let mut desk = Desk::gated(gate.clone());
    gate.release();
    fs::create_dir(desk.path("locked")).unwrap();
    let mode = |desk: &Desk, mode| {
        let mode = fs::Permissions::from_mode(mode);
        fs::set_permissions(desk.path("locked"), mode).unwrap();
    };
    desk.open(&["locked/file", "other"]);
    desk.edit("other", "mine ");
    desk.edit("file", "mine ");
    mode(&desk, 0o555);
    let report = desk.save_all();
    mode(&desk, 0o755);
    // An ordinary user can not write there.
    let is_root = nix::unistd::geteuid().is_root();
    let locked = if is_root {
        "injected save failure"
    } else {
        "Permission denied (os error 13)"
    };
    let expected = [
        format!("file: {locked}"),
        "other: injected save failure".into(),
    ];
    assert_eq!(labels(&report.left), expected);
    assert_eq!(report.saved, 0);
    assert_eq!(desk.read("other"), "other");
    assert!(desk.is_modified("other") && desk.is_modified("file"));
}

/// C5: the text of a tab's turn is saved, and what is typed afterwards is
/// unsaved, not lost.
#[test]
fn typing_goes_on_during_save_all() {
    let gate = SaveGate::pause_publication();
    let mut desk = Desk::gated(gate.clone());
    desk.open(&["a", "b", "c"]);
    for name in ["b", "c", "a"] {
        desk.edit(name, "1 ");
    }
    desk.start(&gate);
    desk.act(Action::Insert("2 ".into()));
    desk.edit("c", "2 ");
    gate.release();
    let report = desk.report();
    assert_eq!((report.saved, report.left.len()), (3, 0));
    assert_eq!(desk.read("a"), "1 a");
    assert_eq!(desk.read("c"), "1 2 c");
    assert!(desk.is_modified("a"));
    assert!(!desk.is_modified("c"));
    desk.show("a");
    assert_eq!(contents(&mut desk.local), "1 2 a");
}

/// C5: a text whose first Save As still runs is one of the files, so what was typed
/// since is saved as well. When that fails, the tab is listed once, with the reason.
#[test]
fn save_all_takes_a_text_that_is_about_to_get_its_file() {
    for fails in [false, true] {
        let gate = SaveGate::pause_publication();
        let mut desk = Desk::gated(gate.clone());
        let label = desk.note("first ");
        let folder = desk.path("folder");
        fs::create_dir(&folder).unwrap();
        desk.act(Action::Save(Some(folder.join("new"))));
        desk.is_writing(&gate);

        desk.act(Action::Insert("second ".into()));
        desk.act(Action::SaveAll);
        if fails {
            fs::remove_dir_all(&folder).unwrap();
        }
        gate.release();
        let report = desk.report();
        assert_eq!(labels(&report.unnamed), Vec::<String>::new(), "{report:?}");
        if fails {
            assert_eq!(report.saved, 0);
            let reason = "No such file or directory (os error 2)";
            assert_eq!(labels(&report.left), [format!("{label}: {reason}")]);
            assert_eq!(contents(&mut desk.local), "first second ");
        } else {
            assert_eq!((report.saved, report.left.len()), (1, 0));
            assert_eq!(desk.read("folder/new"), "first second ");
            assert!(!desk.is_modified("new"));
        }
    }
}

/// C6: the save that runs ends, and nothing after it is saved.
#[test]
fn save_all_can_be_stopped() {
    let gate = SaveGate::pause_publication();
    let mut desk = Desk::gated(gate.clone());
    desk.open(&["a", "b", "c", "d"]);
    for name in ["b", "c", "d", "a"] {
        desk.edit(name, "mine ");
    }
    desk.start(&gate);

    desk.act(Action::StopSaveAll);
    gate.release();
    let report = desk.report();
    assert_eq!((report.saved, report.stopped), (1, Some(3)));
    assert_eq!(desk.read("a"), "mine a");
    for name in ["b", "c", "d"] {
        assert_eq!(desk.read(name), name);
        assert!(desk.is_modified(name));
    }
    // Asked for again, it goes on.
    let report = desk.save_all();
    assert_eq!((report.saved, report.stopped), (3, None));
}

/// Choosing it again while it runs gives every tab another turn.
#[test]
fn save_all_chosen_again_saves_what_was_typed_since() {
    let gate = SaveGate::pause_publication();
    let mut desk = Desk::gated(gate.clone());
    desk.open(&["a", "b"]);
    desk.edit("b", "1 ");
    desk.edit("a", "1 ");
    desk.start(&gate);

    desk.act(Action::Insert("2 ".into()));
    desk.act(Action::SaveAll);
    gate.release();
    let report = desk.report();
    assert_eq!(report.saved, 2);
    assert_eq!(desk.read("a"), "1 2 a");
    assert_eq!(desk.read("b"), "1 b");
}

/// C7: a tab that is given up, closed or moved before its turn is not written.
#[test]
fn save_all_leaves_out_what_is_closed_or_moved() {
    let gate = SaveGate::pause_publication();
    let mut desk = Desk::gated(gate.clone());
    let home = desk.local.session_scope().unwrap();
    desk.act(Action::NewSession("Other".into()));
    let other = desk.local.session_scope().unwrap();
    desk.act(Action::SelectSession(home));
    desk.open(&["a", "discarded", "moved", "kept"]);
    for name in ["discarded", "moved", "kept", "a"] {
        desk.edit(name, "mine ");
    }
    desk.start(&gate);

    let moved = desk.tab("moved");
    desk.move_to(other, moved);
    let discarded = desk.tab("discarded");
    let after = After::Close(discarded);
    assert_eq!(desk.guard(after, 1), Asked::Question(None));
    desk.inbox.try_iter().for_each(drop);
    assert_eq!(desk.answer(Action::Discard(after, None), 1), Asked::GoesOn);
    gate.release();
    // The interface can take its time until it closes the tab.
    let report = desk.report();
    assert_eq!((report.saved, report.left.len()), (2, 0));
    desk.act(Action::RemoveTab(discarded));
    assert_eq!(desk.read("discarded"), "discarded");
    assert_eq!(desk.read("moved"), "moved");
    assert_eq!(desk.read("kept"), "mine kept");
}

impl Desk {
    fn move_to(&mut self, to: crate::recovery::Id, tab: TabId) {
        let from = self.local.session_scope().unwrap();
        let profile = self.local.shared.as_ref().unwrap().profile();
        let sessions = profile.call(|registry| registry.page(None)).unwrap();
        let authority = |id| {
            let session = sessions.iter().find(|session| session.id == id);
            (id, session.unwrap().membership)
        };
        let request = MoveRequest {
            source: authority(from),
            destination: authority(to),
            tabs: vec![tab],
            group: None,
            gate: Arc::default(),
        };
        self.local.move_tabs(&request).unwrap();
    }
}

/// C5: files with one name are told apart by their folder.
#[test]
fn files_of_one_name_are_listed_with_their_folder() {
    let mut desk = Desk::new();
    for name in ["lib/m.rs", "one/src/m.rs", "other.rs", "two/src/m.rs"] {
        fs::create_dir_all(desk.path(name).parent().unwrap()).unwrap();
        desk.open(&[name]);
        desk.act(Action::Insert("mine ".into()));
        fs::write(desk.path(name), "theirs").unwrap();
    }
    let report = desk.save_all();
    assert_eq!(
        labels(&report.left),
        [
            "m.rs in lib: changed on disk",
            "m.rs in one/…: changed on disk",
            "other.rs: changed on disk",
            "m.rs in two/…: changed on disk",
        ]
    );
}

/// C3: ede stores the text of a tab without a file name every few seconds, and the
/// tab has no mark then. It still has no file, so it is listed. So is one whose text
/// has not been loaded since ede started, but not one without a text.
#[test]
fn a_stored_text_without_a_name_is_listed() {
    let often = |options: &Options| Options {
        interval: Duration::from_millis(20),
        ..options.clone()
    };
    let mut desk = Desk::with(|options| window(&often(options)));
    let names = ["one ", "two "].map(|text| desk.note(text));
    desk.act(Action::New);
    desk.until("not stored", |desk| {
        names.iter().all(|name| !desk.is_modified(name))
    });
    let report = desk.save_all();
    assert_eq!((report.saved, report.left.len()), (0, 0));
    let expected = names
        .each_ref()
        .map(|name| format!("{name}: no file name yet"));
    assert_eq!(labels(&report.unnamed), expected);

    let root = desk.path("state");
    let (events, inbox) = mpsc::sync_channel(1 << 16);
    drop(std::mem::replace(
        &mut desk.local,
        coordinator_with_profile(OpenOptions::default(), None),
    ));
    desk.local = window(&often(&Options {
        root,
        ..Options::default()
    }));
    desk.local.events = events;
    desk.inbox = inbox;
    settle(&mut desk.local, |local| !local.tab.screen.loading);
    let is_loaded = |name: &String| {
        let state = desk.local.state(desk.tab(name)).unwrap();
        state.info.is_some()
    };
    assert!(!names.iter().all(is_loaded));
    assert_eq!(labels(&desk.save_all().unnamed), expected);
}

#[test]
fn folders_of_one_name_are_told_apart() {
    for (folders, names) in [
        (
            ["/shop/api/src", "/shop/web/src"].as_slice(),
            ["api/…", "web/…"].as_slice(),
        ),
        (
            &["/s/a/x/src", "/s/b/x/src", "/s/a/y/src"],
            &["a/x/…", "b/x/…", "a/y/…"],
        ),
        // What one has more than the other.
        (&["/s/src", "/s/web/src"], &["src", "web/src"]),
        (&["/src", "/src/src"], &["src", "src/src"]),
        (&["/src", "/web/src"], &["src", "web/src"]),
        (&["/s/s/s", "/s/s/s/s"], &["s", "s/s"]),
    ] {
        let folders: Vec<_> = folders.iter().map(PathBuf::from).collect();
        assert_eq!(super::names_apart(&folders), names, "{folders:?}");
    }
}

/// C8: chosen while a Replace All runs, it saves everything that is replaced.
#[test]
fn save_all_waits_for_replace_all() {
    let mut desk = Desk::new();
    let names: Vec<_> = (0..12).map(|at| format!("word {at}")).collect();
    for name in &names {
        desk.open(&[name]);
    }
    desk.act(replace_all("word", "new", Operation::First));
    desk.until("nothing found", |desk| !desk.local.search.busy());
    desk.act(replace_all("word", "new", Operation::ReplaceAll));
    assert!(desk.local.search.is_replacing());
    let report = desk.save_all();
    assert_eq!((report.saved, report.left.len()), (12, 0));
    for (at, name) in names.iter().enumerate() {
        assert_eq!(desk.read(name), format!("new {at}"));
    }
}

/// C8, C10: a Quit or a close meanwhile does not end that Replace All, or half of the
/// files would be replaced and saved. Canceled it leaves both alone.
#[test]
fn quit_waits_until_everything_is_replaced_and_saved() {
    for (closes, cancels) in [(false, false), (false, true), (true, false)] {
        let mut desk = Desk::new();
        let names: Vec<_> = (0..12).map(|at| format!("word {at}")).collect();
        for name in &names {
            desk.open(&[name]);
        }
        desk.act(replace_all("word", "new", Operation::First));
        desk.until("nothing found", |desk| !desk.local.search.busy());
        desk.act(replace_all("word", "new", Operation::ReplaceAll));
        desk.act(Action::SaveAll);
        let tab = desk.tab("word 0");
        desk.local.active_sequence = 1;
        desk.act(Action::Guard(match closes {
            true => After::Close(tab),
            false => After::Quit,
        }));
        assert!(desk.local.search.is_replacing());
        if closes {
            // Save All has not come to this tab.
            assert_eq!(desk.asked(1), Asked::Question(None));
        } else if !cancels {
            assert_eq!(desk.asked(1), Asked::GoesOn);
            for (at, name) in names.iter().enumerate() {
                let tab = After::QuitTab(desk.tab(name));
                assert_eq!(desk.guard(tab, 2 + at as u64), Asked::GoesOn, "{name}");
            }
        }
        if closes || cancels {
            desk.act(Action::CancelGuard);
            let report = desk.report();
            assert_eq!((report.saved, report.left.len()), (12, 0));
        }
        for (at, name) in names.iter().enumerate() {
            assert_eq!(desk.read(name), format!("new {at}"), "{closes}, {cancels}");
        }
    }
}

/// C9: Quit offers it for a session with several files, and it leaves alone what
/// was decided before.
#[test]
fn quit_saves_all_but_what_was_discarded() {
    let mut desk = Desk::new();
    desk.open(&["a", "b", "c", "single"]);
    for name in ["a", "b", "c"] {
        desk.edit(name, "mine ");
    }
    let [a, b, c] = ["a", "b", "c"].map(|name| After::QuitTab(desk.tab(name)));
    desk.guard(After::Quit, 1);
    assert_eq!(desk.guard(a, 2), Asked::Question(Some(3)));
    assert_eq!(desk.answer(Action::Discard(a, None), 2), Asked::GoesOn);
    assert_eq!(desk.guard(b, 3), Asked::Question(Some(2)));
    assert_eq!(desk.answer(Action::SaveAllGuard(b), 3), Asked::GoesOn);
    assert_eq!(desk.guard(c, 4), Asked::GoesOn);
    assert_eq!(desk.read("a"), "a");
    assert_eq!(desk.read("b"), "mine b");
    assert_eq!(desk.read("c"), "mine c");
    // The next Quit asks about it again, alone.
    desk.guard(After::Quit, 5);
    assert_eq!(desk.guard(a, 6), Asked::Question(None));
    desk.edit("c", "more ");
    desk.guard(After::Quit, 7);
    assert_eq!(desk.guard(a, 8), Asked::Question(Some(2)));
    // Every question of a quit has it as soon as one has, also the last one.
    assert_eq!(desk.answer(Action::SaveGuard(a, None), 8), Asked::GoesOn);
    assert_eq!(desk.guard(c, 9), Asked::Question(Some(1)));
}

/// C10: it does not go on when something is left.
#[test]
fn quit_stops_when_something_is_left() {
    let mut desk = Desk::new();
    desk.open(&["a", "b", "c"]);
    for name in ["a", "b", "c"] {
        desk.edit(name, "mine ");
    }
    fs::write(desk.path("b"), "theirs").unwrap();
    let a = After::QuitTab(desk.tab("a"));
    desk.guard(After::Quit, 1);
    assert_eq!(desk.guard(a, 2), Asked::Question(Some(3)));
    let Asked::Stops(report) = desk.answer(Action::SaveAllGuard(a), 2) else {
        panic!("it went on");
    };
    assert_eq!(report.saved, 2);
    assert_eq!(labels(&report.left), ["b: changed on disk"]);
    assert_eq!(desk.read("b"), "theirs");
    assert!(desk.is_modified("b"));
}

/// C10: canceled, both the quit and the Save All that it started stop.
#[test]
fn canceling_the_quit_stops_its_save_all() {
    let gate = SaveGate::pause_publication();
    let mut desk = Desk::gated(gate.clone());
    desk.open(&["a", "b", "c"]);
    for name in ["a", "b", "c"] {
        desk.edit(name, "mine ");
    }
    let a = After::QuitTab(desk.tab("a"));
    desk.guard(After::Quit, 1);
    assert_eq!(desk.guard(a, 2), Asked::Question(Some(3)));
    desk.act(Action::SaveAllGuard(a));
    desk.is_writing(&gate);
    desk.act(Action::CancelGuard);
    gate.release();
    let report = desk.report();
    assert_eq!((report.saved, report.stopped), (1, Some(2)));
    assert_eq!(desk.read("b"), "b");
}

/// C10: Quit during a Save All of the user waits for it, and canceled it leaves
/// that alone.
#[test]
fn quit_waits_for_save_all() {
    for cancels in [false, true] {
        let gate = SaveGate::pause_publication();
        let mut desk = Desk::gated(gate.clone());
        desk.open(&["a", "b", "c"]);
        for name in ["a", "b", "c"] {
            desk.edit(name, "mine ");
        }
        desk.start(&gate);
        desk.inbox.try_iter().for_each(drop);
        let a = After::QuitTab(desk.tab("a"));
        desk.local.active_sequence = 7;
        desk.act(Action::Guard(a));
        for _ in 0..20 {
            desk.step();
        }
        let is_quiet = desk
            .inbox
            .try_iter()
            .all(|event| !matches!(event, Event::Guard(..) | Event::Proceed(..)));
        assert!(is_quiet, "it did not wait");
        if cancels {
            desk.act(Action::CancelGuard);
            gate.release();
            let report = desk.report();
            assert_eq!((report.saved, report.stopped), (3, None));
        } else {
            gate.release();
            assert_eq!(desk.asked(7), Asked::GoesOn);
        }
        for name in ["a", "b", "c"] {
            assert_eq!(desk.read(name), format!("mine {name}"));
        }
    }
}

impl Desk {
    /// Survey a close of the session. Returns its number, or why it can not be
    /// closed.
    #[track_caller]
    fn survey(&mut self, session: crate::recovery::Id) -> Result<u64, String> {
        self.inbox.try_iter().for_each(drop);
        self.act(Action::CloseSession(CloseCommand::Survey(session)));
        let mut answer = None;
        self.until("no survey", |desk| {
            for event in desk.inbox.try_iter() {
                match event {
                    Event::CloseSurvey(summary) => {
                        let blocker = summary.blockers.first().cloned();
                        answer = Some(blocker.map_or(Ok(summary.plan), Err));
                    }
                    Event::Closed(_, Err(error)) => answer = Some(Err(error.message)),
                    _ => {}
                }
            }
            answer.is_some()
        });
        answer.unwrap()
    }
}

/// C11: a close offers it, saves what is undecided, and ends with the session
/// closed.
#[test]
fn a_close_saves_all_but_what_was_discarded() {
    let mut desk = Desk::new();
    desk.act(Action::NewSession("Docs".into()));
    let docs = desk.local.session_scope().unwrap();
    desk.open(&["a", "b", "c"]);
    for name in ["a", "b", "c"] {
        desk.edit(name, "mine ");
    }
    let [a, b] = ["a", "b"].map(|name| After::CloseSession(desk.tab(name)));
    let plan = desk.survey(docs).unwrap();
    desk.local.active_sequence = 1;
    desk.act(Action::CloseSession(CloseCommand::Choose(
        plan,
        CloseChoice::Close,
    )));
    assert_eq!(desk.asked(1), Asked::Question(Some(3)));
    assert_eq!(desk.answer(Action::Discard(a, None), 1), Asked::GoesOn);
    desk.local.active_sequence = 2;
    desk.act(Action::CloseSession(CloseCommand::Step(plan)));
    assert_eq!(desk.asked(2), Asked::Question(Some(2)));
    assert_eq!(desk.answer(Action::SaveAllGuard(b), 2), Asked::GoesOn);
    desk.act(Action::CloseSession(CloseCommand::Step(plan)));
    let mut closed = None;
    desk.until("not closed", |desk| {
        let mut events = desk.inbox.try_iter();
        closed = events.find_map(|event| match event {
            Event::Closed(_, result) => Some(result),
            _ => None,
        });
        closed.is_some()
    });
    assert_eq!(closed, Some(Ok("Closed Docs".into())));
    assert_eq!(desk.read("a"), "a");
    assert_eq!(desk.read("b"), "mine b");
    assert_eq!(desk.read("c"), "mine c");
}

/// C11: it can not be closed while Save All runs in it.
#[test]
fn a_session_is_not_closed_during_save_all() {
    let gate = SaveGate::pause_publication();
    let mut desk = Desk::gated(gate.clone());
    desk.act(Action::NewSession("Docs".into()));
    let session = desk.local.session_scope().unwrap();
    desk.open(&["a", "b"]);
    for name in ["a", "b"] {
        desk.edit(name, "mine ");
    }
    desk.start(&gate);

    let blocker = desk.survey(session).unwrap_err();
    assert!(
        blocker.contains("Save All is still running in it."),
        "{blocker}"
    );
    gate.release();
    desk.report();
    assert!(desk.survey(session).is_ok());
}
