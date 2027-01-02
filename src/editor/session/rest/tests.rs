//! Tabs that sleep, wake and load on demand, in a real editor without a
//! terminal.

use super::*;
use crate::{
    command::{Command, Movement},
    document::OpenOptions,
    editor::{
        search::{Operation, SearchRequest},
        servers::tests::Setup,
        tests::{contents, coordinator, saved, stream},
    },
    search::Query,
};
use nix::libc;
use std::{
    collections::VecDeque,
    fs,
    io::{self, Write},
    sync::{
        atomic::AtomicBool,
        mpsc::{Receiver, sync_channel},
    },
};

fn with_awake(awake_tabs: usize) -> Coordinator {
    let mut options = OpenOptions::default();
    options.limits.awake_tabs = awake_tabs;
    coordinator(options)
}

/// A window on the profile below `root` that keeps its working files in
/// `working`.
fn window(root: &Path, working: &Path) -> Coordinator {
    window_with(
        root,
        OpenOptions {
            working_directory: Some(working.to_owned()),
            ..OpenOptions::default()
        },
    )
}

/// A window on the profile below `root`.
fn window_with(root: &Path, options: OpenOptions) -> Coordinator {
    let mut window = coordinator(options);
    let profile = crate::recovery::Options {
        root: root.join("state"),
        ..Default::default()
    };
    window.shared = Some(crate::editor::shared::Shared::new(profile).unwrap());
    window.attach_startup(false, None).unwrap();
    window
}

fn close(mut window: Coordinator) {
    window.action(Action::FinishQuit).unwrap();
    until(&mut window, "it did not quit", |window| window.quit_ready);
}

/// The working files of the only tab that sleeps, given the folder of all.
fn files_asleep(working: &Path) -> std::path::PathBuf {
    let folders = fs::read_dir(working).unwrap();
    let mut asleep: Vec<_> = folders
        .map(|entry| entry.unwrap().path())
        .filter(|folder| folder.join("view").exists())
        .collect();
    assert_eq!(asleep.len(), 1, "{asleep:?}");
    asleep.remove(0)
}

/// Run `worker` until `done` holds.
fn until(worker: &mut Coordinator, what: &str, done: impl Fn(&Coordinator) -> bool) {
    let deadline = crate::test_support::deadline();
    while !done(worker) {
        assert!(Instant::now() < deadline, "{what}");
        assert!(worker.poll_background());
        thread::sleep(Duration::from_millis(1));
    }
}

fn asleep(worker: &Coordinator, id: TabId) -> bool {
    worker.state(id).unwrap().rest == Rest::Asleep
}

fn shown(worker: &Coordinator) -> TabId {
    worker.tab.screen.tab.unwrap()
}

/// Holds one kind of operation while it is armed, until it is released.
#[derive(Debug)]
struct Hold {
    point: document::IoPoint,
    fail: Option<i32>,
    armed: AtomicBool,
    held: AtomicBool,
}

impl Hold {
    fn at(point: document::IoPoint) -> Arc<Self> {
        Self::new(point, None)
    }

    /// Make the operation fail with the system's error `code` in place of
    /// holding it.
    fn failing(point: document::IoPoint, code: i32) -> Arc<Self> {
        Self::new(point, Some(code))
    }

    fn new(point: document::IoPoint, fail: Option<i32>) -> Arc<Self> {
        Arc::new(Self {
            point,
            fail,
            armed: AtomicBool::new(false),
            held: AtomicBool::new(false),
        })
    }

    fn arm(&self) {
        self.armed.store(true, Ordering::Release);
    }

    fn holds(&self) -> bool {
        self.held.load(Ordering::Acquire)
    }

    fn release(&self) {
        self.held.store(false, Ordering::Release);
    }

    /// An editor in which this happens, and in which no tab sleeps by itself
    /// for having been left.
    fn editor(self: &Arc<Self>) -> Coordinator {
        coordinator(OpenOptions {
            faults: Some(self.clone()),
            ..OpenOptions::default()
        })
    }
}

impl document::FaultInjector for Hold {
    fn check(&self, point: document::IoPoint) -> io::Result<()> {
        if point == self.point && self.armed.swap(false, Ordering::AcqRel) {
            if let Some(code) = self.fail {
                return Err(io::Error::from_raw_os_error(code));
            }
            self.held.store(true, Ordering::Release);
            while self.holds() {
                thread::sleep(Duration::from_millis(1));
            }
        }
        Ok(())
    }
}

/// Tab `id` does not go to sleep, whatever the number of tabs.
fn stays(worker: &mut Coordinator, id: TabId, why: &str) {
    assert_eq!(worker.put_to_sleep(&[id]), 0, "it sleeps: {why}");
    assert!(!asleep(worker, id), "{why}");
}

/// Tab `id` can sleep now, or soon. It is awake afterwards.
fn can_sleep(worker: &mut Coordinator, id: TabId, after: &str) {
    let deadline = crate::test_support::deadline();
    while worker.put_to_sleep(&[id]) == 0 {
        let state = worker.state(id).unwrap();
        let message = &state.screen.message;
        assert!(Instant::now() < deadline, "awake after {after}: {message}");
        assert!(worker.poll_background());
        thread::sleep(Duration::from_millis(1));
    }
    assert!(asleep(worker, id));
    worker.need(id).unwrap();
    assert!(!asleep(worker, id));
}

/// Open a file `name` with `text` and show it.
fn file(worker: &mut Coordinator, root: &Path, name: &str, text: &str) -> TabId {
    let path = root.join(name);
    fs::write(&path, text).unwrap();
    worker.open_and_switch(&path).unwrap();
    shown(worker)
}

/// Collect what `worker` tells from now on.
fn listen(worker: &mut Coordinator) -> Receiver<Event> {
    let (events, inbox) = sync_channel(256);
    worker.events = events;
    inbox
}

/// Everything about the tab on screen that a sleep must not change.
#[derive(Debug, PartialEq)]
struct Seen {
    text: String,
    position: Position,
    extra: Vec<Position>,
    whole_word: bool,
    scroll: (u64, u64),
    modified: bool,
    revision: u64,
    undo_views: (VecDeque<(Selections, Selections)>, usize),
    /// Where moving up or down goes on.
    preferred: (Option<u64>, Vec<u64>),
}

fn look(worker: &mut Coordinator) -> Seen {
    let text = contents(worker);
    let state = &worker.tab;
    let (steps, done, _) = state.undo_views.parts();
    Seen {
        text,
        position: state.screen.position,
        extra: state.screen.extra.to_vec(),
        whole_word: state.whole_word,
        scroll: (state.top, state.left),
        modified: state.screen.modified,
        revision: state.info.as_ref().unwrap().revision.0,
        undo_views: (steps.clone(), done),
        preferred: (state.preferred, state.preferred_all.clone()),
    }
}

/// Something the user does, by name.
type Step = (&'static str, fn(&mut Coordinator, &Path));

fn act(worker: &mut Coordinator, action: Action) {
    worker.action(action).unwrap();
}

fn command(worker: &mut Coordinator, command: Command) {
    act(worker, Action::Command(command));
}

/// Replace every `line` in the tab on screen.
fn replace_all(worker: &mut Coordinator) {
    start_replace_all(worker, false);
    until(worker, "Replace All did not end", |worker| {
        !worker.search.busy()
    });
}

/// Begin to replace every `line`, also in the other tabs of the session if
/// `all`.
fn start_replace_all(worker: &mut Coordinator, all: bool) {
    start_search(worker, Operation::ReplaceAll, all);
}

/// Begin `operation` with `line` as the text to find.
fn start_search(worker: &mut Coordinator, operation: Operation, all: bool) {
    act(
        worker,
        Action::Search(SearchRequest {
            replacement_scope: None,
            navigation: None,
            query: Query {
                literal: "line".into(),
                ..Query::default()
            },
            replacement: "row".into(),
            all,
            operation,
            browse: false,
            expected: None,
            folder: None,
            count: None,
        }),
    );
}

/// One step for each kind of edit and of movement.
const EDITING: &[Step] = &[
    ("start", |w, _| {
        command(w, Command::Move(Movement::Start, false))
    }),
    ("type", |w, _| act(w, Action::Insert("typed ".into()))),
    ("a new line", |w, _| command(w, Command::Newline)),
    ("a tab", |w, _| command(w, Command::Tab)),
    ("move", |w, _| {
        command(w, Command::Move(Movement::Down, false))
    }),
    ("select", |w, _| {
        command(w, Command::Move(Movement::End, true))
    }),
    ("cut", |w, _| {
        act(
            w,
            Action::Clipboard {
                cut: true,
                system: None,
            },
        )
    }),
    ("move away", |w, _| {
        command(w, Command::Move(Movement::PageDown, false))
    }),
    ("paste", |w, _| command(w, Command::Paste)),
    ("delete", |w, _| command(w, Command::Delete)),
    ("backspace", |w, _| command(w, Command::Backspace)),
    ("scroll", |w, _| act(w, Action::Scroll(7, 0))),
    ("to a word", |w, _| {
        command(w, Command::Move(Movement::Down, false));
        command(w, Command::Move(Movement::Home, false));
    }),
    ("one occurrence", |w, _| {
        command(w, Command::SelectNextOccurrence)
    }),
    ("another occurrence", |w, _| {
        command(w, Command::SelectNextOccurrence)
    }),
    ("type at both", |w, _| act(w, Action::Insert("two".into()))),
    ("again", |w, _| act(w, Action::Insert(" carets".into()))),
    ("undo one", |w, _| command(w, Command::Undo)),
    ("undo another", |w, _| command(w, Command::Undo)),
    ("redo", |w, _| command(w, Command::Redo)),
    ("every occurrence", |w, _| {
        act(w, Action::ClearSelection);
        for movement in [Movement::Start, Movement::PageDown, Movement::Home] {
            command(w, Command::Move(movement, false));
        }
        command(w, Command::SelectNextOccurrence);
        command(w, Command::SelectAllOccurrences);
    }),
    ("type at all", |w, _| act(w, Action::Insert("all".into()))),
    ("down with every caret", |w, _| {
        command(w, Command::Move(Movement::End, false));
        command(w, Command::Move(Movement::Down, false));
    }),
    ("one caret", |w, _| {
        command(w, Command::Move(Movement::Start, false))
    }),
    ("replace all", |w, _| replace_all(w)),
    ("undo the replacement", |w, _| command(w, Command::Undo)),
    ("replace again", |w, _| replace_all(w)),
];

/// Steps for a tab with a file, after those of [`EDITING`].
const SAVING: &[Step] = &[
    ("save", |w, _| {
        act(w, Action::Save(None));
        saved(w);
    }),
    ("change on disk", |w, root| {
        let changed = contents(w).replacen("row", "disk", 3);
        fs::write(root.join("file"), changed).unwrap();
        until(w, "it was not refreshed", |w| {
            w.tab.screen.message.starts_with("Refreshed from ")
        });
    }),
    ("type more", |w, _| act(w, Action::Insert("more ".into()))),
    ("save elsewhere", |w, root| {
        act(w, Action::Save(Some(root.join("copy"))));
        saved(w);
    }),
    ("type at last", |w, _| {
        act(w, Action::Insert("last ".into()))
    }),
];

/// What the tab under test is.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    /// A file, opened as usual.
    File,
    /// A file whose working files are written anew after every step.
    Compacted,
    /// The text of a finished standard input.
    Stdin,
    /// A file of a server.
    Server,
    /// A scratch from an earlier start of ede. It sleeps only when the profile
    /// has its text.
    Restored,
}

/// The text that every run starts from: long enough to scroll, with a word in
/// every line and line endings of both kinds.
fn sample() -> String {
    (0..90)
        .map(|n| format!("line {n} é\tend{}", if n % 7 == 0 { "\r\n" } else { "\n" }))
        .collect()
}

/// Do every step in the tab of `kind`. Leave it for another tab after each, and
/// return. With `sleeping`, it has to go to sleep meanwhile, and otherwise it
/// must not. Returns what the tab looks like after each step.
fn run(kind: Kind, sleeping: bool) -> Vec<(String, Seen)> {
    let root = tempfile::tempdir().unwrap();
    let working = tempfile::tempdir().unwrap();
    let awake_tabs = if sleeping { 1 } else { 12 };
    let setup = (kind == Kind::Server).then(Setup::new).flatten();
    let folder = setup.as_ref().map(|setup| setup.remote.path(""));
    let folder = folder.as_deref().unwrap_or(root.path());
    let mut worker = if let Some(setup) = &setup {
        let mut worker = setup.window().local;
        worker.awake_limit = awake_tabs;
        worker
    } else if kind == Kind::Restored {
        let mut before = window(root.path(), working.path());
        act(&mut before, Action::New);
        act(&mut before, Action::Insert(sample()));
        close(before);
        let mut worker = window(root.path(), working.path());
        worker.awake_limit = awake_tabs;
        worker.set_shared_interval(Duration::ZERO);
        worker
    } else {
        with_awake(awake_tabs)
    };
    if setup.is_none() {
        worker.start_file_monitor().unwrap();
    }
    act(
        &mut worker,
        Action::Size {
            width: 60,
            height: 20,
            generation: 1,
            search_cover: 0,
            numbers: false,
        },
    );
    let mut other = worker.tab.screen.tab;
    let mut steps = EDITING.to_vec();
    let tab = if kind == Kind::Restored {
        let restored = shown(&worker);
        act(&mut worker, Action::New);
        other = worker.tab.screen.tab;
        worker.switch_tab(restored).unwrap();
        until(&mut worker, "the scratch did not load", |worker| {
            !worker.tab.screen.loading
        });
        restored
    } else if kind == Kind::Stdin {
        let (tab, mut writer) = stream(&mut worker);
        writer.write_all(sample().as_bytes()).unwrap();
        // The view follows the text that arrives, but not text that arrives
        // together with the end of the input.
        let all = ("live".len() + sample().len()) as u64;
        until(&mut worker, "the input did not arrive", |worker| {
            worker.state(tab).unwrap().info.as_ref().unwrap().len == all
        });
        drop(writer);
        until(&mut worker, "the input did not end", |worker| {
            worker.state(tab).unwrap().live.is_none()
        });
        tab
    } else {
        fs::write(folder.join("file"), sample()).unwrap();
        if let Some(setup) = &setup {
            // The tab beside it is one of the same session.
            fs::write(folder.join("other"), "other").unwrap();
            for name in ["other", "file"] {
                other = worker.tab.screen.tab;
                setup.open(&mut worker, &folder.join(name));
            }
        } else {
            worker.open_and_switch(&folder.join("file")).unwrap();
        }
        steps.extend(SAVING);
        shown(&worker)
    };

    let other = other.unwrap();
    let mut seen = Vec::new();
    let mut check = |worker: &mut Coordinator, name: &str| {
        if kind == Kind::Compacted {
            let document = worker.document().unwrap();
            worker.call(Request::Compact(document)).unwrap();
            worker.refresh().unwrap();
        }
        // A scratch counts as changed until its text is stored.
        until(worker, "it was not stored", |worker| {
            kind != Kind::Restored || !worker.tab.screen.modified
        });
        let before = look(worker);
        worker.switch_tab(other).unwrap();
        if sleeping {
            until(
                worker,
                &format!("{kind:?} stays awake after {name}"),
                |worker| asleep(worker, tab),
            );
        } else {
            worker.poll_background();
            assert!(!asleep(worker, tab));
        }
        worker.switch_tab(tab).unwrap();
        assert_eq!(
            look(worker),
            before,
            "{kind:?}: a visit elsewhere after {name}"
        );
        seen.push((name.to_owned(), before));
    };
    check(&mut worker, "opening");
    for (name, step) in &steps {
        step(&mut worker, folder);
        check(&mut worker, name);
    }
    for command in [Command::Undo, Command::Redo] {
        for count in 1.. {
            let before = worker.tab.info.as_ref().unwrap().revision;
            worker.action(Action::Command(command)).unwrap();
            if worker.tab.info.as_ref().unwrap().revision == before {
                assert!(count > 5, "{command:?} ended after {count}");
                break;
            }
            check(&mut worker, &format!("{command:?} {count}"));
        }
    }
    assert_eq!(worker.service.asleep_requests(), 0);
    seen
}

/// C1: every edit does the same, whether the tab sleeps after each or never,
/// and Undo and Redo go through the same texts and carets.
#[test]
fn a_sleep_after_every_step_changes_nothing() {
    for kind in [Kind::File, Kind::Compacted, Kind::Stdin, Kind::Restored] {
        compare(kind);
    }
}

/// C16 of the files of a server: the same for one of those.
#[test]
fn a_sleep_changes_nothing_in_a_file_of_a_server() {
    if Setup::new().is_some() {
        compare(Kind::Server);
    }
}

/// Every step with and without a sleep.
fn compare(kind: Kind) {
    let (awake, slept) = (run(kind, false), run(kind, true));
    for ((name, awake), (_, slept)) in awake.iter().zip(&slept) {
        assert_eq!(slept, awake, "{kind:?}: {name}");
    }
    assert_eq!(awake.len(), slept.len());
    // The steps did what they say.
    let of = |wanted: &str| {
        let mut all = slept.iter();
        &all.find(|(name, _)| name == wanted).unwrap().1
    };
    assert_eq!(of("another occurrence").extra.len(), 1);
    assert!(of("every occurrence").extra.len() > 50);
    assert!(of("down with every caret").preferred.1.len() > 50);
    assert!(of("scroll").scroll.0 > 0);
    assert!(!of("replace all").text.contains("line"));
    assert!(of("undo the replacement").text.contains("line"));
    if matches!(kind, Kind::File | Kind::Compacted | Kind::Server) {
        assert!(of("change on disk").text.contains("disk"));
        assert!(!of("save").modified && of("type more").modified);
    }
}

/// C5: a tab stays awake as long as it is on screen or is being loaded.
#[test]
fn a_shown_or_loading_tab_stays_awake() {
    let root = tempfile::tempdir().unwrap();
    let mut worker = with_awake(12);
    let other = shown(&worker);
    let tab = file(&mut worker, root.path(), "file", "text");
    stays(&mut worker, tab, "on screen");
    worker.switch_tab(other).unwrap();
    can_sleep(&mut worker, tab, "leaving it");

    let path = root.path().join("late");
    fs::write(&path, "late").unwrap();
    worker.add_named(&path, false).unwrap();
    let late = worker.session_tab_at(&path).unwrap();
    assert_eq!(worker.state(late).unwrap().rest, Rest::NotLoaded);
    stays(&mut worker, late, "not loaded");
    worker.need(late).unwrap();
    assert!(worker.loads_file(late));
    stays(&mut worker, late, "to be loaded");
    worker.poll_opens().unwrap();
    stays(&mut worker, late, "loading");
    can_sleep(&mut worker, late, "loading");
}

/// C5: a tab stays awake while a save of it runs or waits, and when it is not
/// certain what a save has done.
#[test]
fn a_tab_being_saved_stays_awake() {
    let root = tempfile::tempdir().unwrap();
    let hold = Hold::at(document::IoPoint::Sync);
    let mut worker = hold.editor();
    let other = shown(&worker);
    let running = file(&mut worker, root.path(), "running", "text");
    act(&mut worker, Action::Insert("new ".into()));
    let queued = file(&mut worker, root.path(), "queued", "text");
    act(&mut worker, Action::Insert("new ".into()));
    worker.switch_tab(other).unwrap();
    hold.arm();
    worker.queue_save(running, None).unwrap();
    until(&mut worker, "the save did not start", |_| hold.holds());
    worker.queue_save(queued, None).unwrap();
    stays(&mut worker, running, "being saved");
    stays(&mut worker, queued, "waiting to be saved");
    hold.release();
    can_sleep(&mut worker, running, "its save");
    can_sleep(&mut worker, queued, "its save");
    for name in ["running", "queued"] {
        let text = fs::read_to_string(root.path().join(name)).unwrap();
        assert_eq!(text, "new text", "{name}");
    }

    let hold = Hold::failing(document::IoPoint::DirectorySync, libc::EIO);
    let mut worker = hold.editor();
    let other = shown(&worker);
    let tab = file(&mut worker, root.path(), "uncertain", "text");
    act(&mut worker, Action::Insert("new ".into()));
    worker.switch_tab(other).unwrap();
    hold.arm();
    worker.queue_save(tab, None).unwrap();
    until(&mut worker, "the save did not fail", |worker| {
        worker.state(tab).unwrap().uncertain.is_some()
    });
    stays(&mut worker, tab, "an uncertain save");
    let path = root.path().join("elsewhere");
    worker.queue_save(tab, Some(path)).unwrap();
    until(&mut worker, "the save did not end", |worker| {
        worker.state(tab).unwrap().uncertain.is_none()
    });
    can_sleep(&mut worker, tab, "the save that settled it");
}

/// C5, C11: a tab stays awake while a paste for it arrives, while its caret is
/// still to be placed after an edit, and while anything reads its text or
/// prepares an edit of it.
#[test]
fn a_tab_that_is_read_or_edited_stays_awake() {
    let root = tempfile::tempdir().unwrap();
    let mut worker = with_awake(12);
    let other = shown(&worker);
    let tab = file(&mut worker, root.path(), "file", "text");
    worker.switch_tab(other).unwrap();
    let document = worker.state(tab).unwrap().screen.document.unwrap();

    worker.view_cancel.set_receiving(Some(tab));
    stays(&mut worker, tab, "a paste arrives");
    worker.view_cancel.set_receiving(None);
    can_sleep(&mut worker, tab, "the paste");

    // Input that waits is no reason: it wakes its tab when its turn comes. In
    // a busy window something always waits, and most of it is for every tab.
    let queued = Action::CycleTab(false);
    let epochs = worker.view_cancel.epochs(&queued);
    epochs.iter().for_each(|epoch| epoch.admit());
    can_sleep(&mut worker, tab, "queueing an action");
    for epoch in epochs.iter() {
        epoch.pending.fetch_sub(1, Ordering::AcqRel);
    }

    worker.state_mut(tab).unwrap().pending_edit = Some(CommittedEdit {
        known: false,
        before: Position::default().into(),
        endpoints: vec![0],
        primary: 0,
        history_pruned: 0,
    });
    stays(&mut worker, tab, "an edit without its caret");
    worker.state_mut(tab).unwrap().pending_edit = None;
    can_sleep(&mut worker, tab, "the edit");

    worker.state_mut(tab).unwrap().reopen = Some(Reopen::Comparison);
    stays(&mut worker, tab, "its file is to be opened again");
    worker.state_mut(tab).unwrap().reopen = None;
    can_sleep(&mut worker, tab, "opening it again");

    let expected = worker.state(tab).unwrap().info.as_ref().unwrap().revision;
    for (what, request) in [
        ("a search", Request::BackgroundSnapshot(document)),
        ("a prepared edit", Request::PrepareEdit(document)),
        (
            "a staged edit",
            Request::BeginTransaction { document, expected },
        ),
    ] {
        let held = worker.call_background(request).unwrap();
        stays(&mut worker, tab, what);
        drop(held);
        can_sleep(&mut worker, tab, what);
    }
}

/// C5: a tab stays awake while the new contents of its file are prepared.
#[test]
fn a_tab_being_refreshed_stays_awake() {
    let root = tempfile::tempdir().unwrap();
    let hold = Hold::at(document::IoPoint::Verify);
    let mut worker = hold.editor();
    worker.start_file_monitor().unwrap();
    let other = shown(&worker);
    let tab = file(&mut worker, root.path(), "file", "text");
    worker.switch_tab(other).unwrap();
    hold.arm();
    fs::write(root.path().join("file"), "changed").unwrap();
    until(&mut worker, "the refresh did not start", |_| hold.holds());
    assert!(worker.refreshing(tab));
    stays(&mut worker, tab, "being refreshed");
    hold.release();
    until(&mut worker, "it was not refreshed", |worker| {
        worker.state(tab).unwrap().info.as_ref().unwrap().len == 7
    });
    can_sleep(&mut worker, tab, "the refresh");
}

/// C5: a scratch stays awake while the text that another window gave it is read.
#[test]
fn a_scratch_being_refreshed_stays_awake() {
    let root = tempfile::tempdir().unwrap();
    let hold = Hold::at(document::IoPoint::Read);
    let options = OpenOptions {
        faults: Some(hold.clone()),
        ..OpenOptions::default()
    };
    let mut worker = window_with(root.path(), options);
    act(&mut worker, Action::New);
    act(&mut worker, Action::Insert("mine".into()));
    let scratch = shown(&worker);
    worker.set_shared_interval(Duration::ZERO);
    act(&mut worker, Action::New);
    until(&mut worker, "it was not stored", |worker| {
        !worker.awaits_checkpoint(scratch)
    });

    let mut there = window_with(root.path(), OpenOptions::default());
    there.set_shared_interval(Duration::ZERO);
    let label = |tab: &&Tab| tab.label.clone();
    let mine = worker.tabs.with_id(scratch);
    let mine = mine.as_ref().map(label).unwrap();
    let same = there.tabs.iter().find(|tab| tab.label == mine).unwrap().id;
    there.switch_tab(same).unwrap();
    until(&mut there, "it did not load", |there| {
        !there.tab.screen.loading
    });
    act(&mut there, Action::Insert("theirs ".into()));
    hold.arm();
    let deadline = crate::test_support::deadline();
    let mut opened = false;
    while !hold.holds() {
        assert!(Instant::now() < deadline, "the new text was not read");
        there.poll_background();
        worker.poll_background();
        if worker
            .opening
            .as_ref()
            .is_some_and(|job| job.tab == scratch)
        {
            stays(&mut worker, scratch, "its new text is opened");
            opened = true;
        }
    }
    assert!(opened);
    stays(&mut worker, scratch, "its new text is compared");
    hold.release();
    until(&mut worker, "it was not refreshed", |worker| {
        worker.state(scratch).unwrap().info.as_ref().unwrap().len == 11
    });
    can_sleep(&mut worker, scratch, "the refresh");
}

/// C5: a tab with a working file that has no name stays awake. The next
/// compaction names it again.
#[test]
fn a_tab_with_a_nameless_file_stays_awake() {
    let root = tempfile::tempdir().unwrap();
    let hold = Hold::failing(document::IoPoint::KeepName, libc::EIO);
    let mut worker = hold.editor();
    let other = shown(&worker);
    let tab = file(&mut worker, root.path(), "file", "text");
    act(&mut worker, Action::Insert("new ".into()));
    let document = worker.document().unwrap();
    worker.switch_tab(other).unwrap();
    hold.arm();
    worker.call(Request::Compact(document)).unwrap();
    stays(&mut worker, tab, "a file has no name");
    worker.call(Request::Compact(document)).unwrap();
    can_sleep(&mut worker, tab, "another compaction");
    worker.switch_tab(tab).unwrap();
    assert_eq!(contents(&mut worker), "new text");
}

/// C5: input that arrives over time is read by this window alone, so its tabs
/// never sleep, however many tabs there are. The text of an input that has ended is
/// a text like any other.
#[test]
fn a_tab_that_follows_its_source_stays_awake() {
    use crate::remote::{
        Policy, Url,
        test_server::{Route, Server},
    };
    let root = tempfile::tempdir().unwrap();
    let mut worker = with_awake(1);
    let other = shown(&worker);
    let (input, mut writer) = stream(&mut worker);
    let mut live = vec![input];
    for n in 0..2 {
        let path = root.path().join(format!("log{n}"));
        fs::write(&path, "first\n").unwrap();
        act(&mut worker, Action::Follow(path));
        live.push(shown(&worker));
    }
    let server = Server::http(vec![Route::ok("/page", None, b"remote\n")]);
    let policy = Arc::new(Policy {
        enabled: true,
        http: true,
        domains: vec!["127.0.0.1".into()],
        ..Policy::default()
    });
    act(
        &mut worker,
        Action::OpenUrl(Box::new(crate::remote::Request {
            url: Url::parse(&server.url("127.0.0.1", "/page")).unwrap(),
            policy,
            env_proxy: false,
            validators: Default::default(),
        })),
    );
    live.push(shown(&worker));
    worker.switch_tab(other).unwrap();
    until(&mut worker, "not everything arrived", |worker| {
        let mut states = live.iter().map(|id| worker.state(*id).unwrap());
        states.all(|state| state.info.as_ref().is_some_and(|info| info.len != 0))
    });
    for id in &live {
        stays(&mut worker, *id, "it is live");
    }
    let path = root.path().join("log1");
    let mut log = fs::File::options().append(true).open(&path).unwrap();
    log.write_all(b"second\n").unwrap();
    until(&mut worker, "the log did not grow", |worker| {
        worker.state(live[2]).unwrap().info.as_ref().unwrap().len == 13
    });

    writer.write_all(b" end").unwrap();
    drop(writer);
    until(&mut worker, "the finished input stays awake", |worker| {
        asleep(worker, input)
    });
    assert!(live[1..].iter().all(|id| !asleep(&worker, *id)));
    worker.switch_tab(input).unwrap();
    assert_eq!(contents(&mut worker), "live end");
}

/// C5: the saved version that a conflict is compared with is in no catalog, so
/// its tab stays awake.
#[test]
fn a_comparison_stays_awake() {
    let root = tempfile::tempdir().unwrap();
    let mut worker = with_awake(12);
    let inbox = listen(&mut worker);
    let other = shown(&worker);
    let tab = file(&mut worker, root.path(), "file", "text");
    act(&mut worker, Action::Insert("mine ".into()));
    fs::write(root.path().join("file"), "theirs").unwrap();
    act(&mut worker, Action::Save(None));
    saved(&mut worker);
    let conflict = inbox
        .try_iter()
        .find_map(|event| match event {
            Event::Saved(_, SaveResult::Conflict(conflict), _) => Some(conflict),
            _ => None,
        })
        .expect("a conflict");
    // The conflict is about the text and not about its working files.
    worker.switch_tab(other).unwrap();
    assert_eq!(worker.put_to_sleep(&[tab]), 1);
    act(&mut worker, Action::OpenSavedVersion(conflict));
    let comparison = shown(&worker);
    assert_ne!(comparison, tab);
    until(&mut worker, "the saved version did not load", |worker| {
        !worker.tab.screen.loading
    });
    assert_eq!(contents(&mut worker), "theirs");
    worker.switch_tab(other).unwrap();
    stays(&mut worker, comparison, "a comparison");
}

/// Everything told since the last look.
fn told(inbox: &Receiver<Event>) -> Vec<Event> {
    inbox.try_iter().collect()
}

/// A tab `name` with the unsaved text `mine NAME`, asleep behind another tab.
fn edited_and_asleep(worker: &mut Coordinator, root: &Path, name: &str) -> TabId {
    let other = shown(worker);
    let tab = file(worker, root, name, name);
    act(worker, Action::Insert("mine ".into()));
    worker.switch_tab(other).unwrap();
    assert_eq!(worker.put_to_sleep(&[tab]), 1);
    tab
}

/// C6: Quit and Close ask about unsaved edits in a sleeping tab without waking
/// it. Save writes the edited text, and Discard leaves the file alone.
#[test]
fn a_sleeping_tab_is_asked_about_and_saved_or_discarded() {
    for quit in [true, false] {
        for save in [true, false] {
            let case = format!("quit {quit}, save {save}");
            let root = tempfile::tempdir().unwrap();
            let mut worker = with_awake(12);
            let inbox = listen(&mut worker);
            let tab = edited_and_asleep(&mut worker, root.path(), "file");
            let after = if quit {
                act(&mut worker, Action::Guard(After::Quit));
                let asked = told(&inbox).into_iter().find_map(|event| match event {
                    Event::QuitTabs(_, tabs) => Some(tabs),
                    _ => None,
                });
                let asked = asked.expect("the tabs to ask about");
                assert!(asked.iter().any(|(id, _)| *id == tab), "{case}");
                After::QuitTab(tab)
            } else {
                After::Close(tab)
            };
            act(&mut worker, Action::Guard(after));
            let dirty = told(&inbox).into_iter().find_map(|event| match event {
                Event::Guard(_, at, dirty) if at == after => Some(dirty),
                _ => None,
            });
            assert_eq!(dirty, Some(true), "{case}");
            assert!(asleep(&worker, tab), "{case}: the question woke it");

            if save {
                act(&mut worker, Action::SaveGuard(after, None));
                saved(&mut worker);
                assert!(!worker.state(tab).unwrap().screen.modified);
            } else {
                act(&mut worker, Action::Discard(after, None));
                assert!(asleep(&worker, tab), "{case}: Discard woke it");
            }
            let goes_on = |event: &Event| match event {
                Event::Proceed(_, at) | Event::Guard(_, at, false) => *at == after,
                _ => false,
            };
            assert!(told(&inbox).iter().any(goes_on), "{case}");
            let expected = if save { "mine file" } else { "file" };
            let text = fs::read_to_string(root.path().join("file")).unwrap();
            assert_eq!(text, expected, "{case}");
            if !quit {
                act(&mut worker, Action::RemoveTab(tab));
                assert!(worker.state(tab).is_none());
            }
        }
    }
}

/// C7: a file that changed while its tab slept is noticed as the tab wakes. A
/// tab without edits takes the new text as one more undo step.
#[test]
fn a_file_that_changed_while_its_tab_slept_is_read_again() {
    let root = tempfile::tempdir().unwrap();
    let mut worker = with_awake(12);
    worker.start_file_monitor().unwrap();
    let other = shown(&worker);
    let tab = file(&mut worker, root.path(), "file", "first");
    act(&mut worker, Action::Insert("my ".into()));
    act(&mut worker, Action::Save(None));
    saved(&mut worker);
    worker.switch_tab(other).unwrap();
    assert_eq!(worker.put_to_sleep(&[tab]), 1);
    fs::write(root.path().join("file"), "second").unwrap();
    let deadline = Instant::now() + Duration::from_millis(50);
    while Instant::now() < deadline {
        worker.poll_background();
    }
    assert!(asleep(&worker, tab), "a change on disk woke it");
    let later = Instant::now() + Duration::from_secs(3600);
    worker.monitor.as_mut().unwrap().due = later;
    worker.switch_tab(tab).unwrap();
    assert_eq!(contents(&mut worker), "my first");
    until(
        &mut worker,
        "the change was not noticed at once",
        |worker| worker.tab.info.as_ref().unwrap().len == 6,
    );
    for (undo, text) in [
        (Command::Undo, "my first"),
        (Command::Undo, "first"),
        (Command::Redo, "my first"),
        (Command::Redo, "second"),
    ] {
        command(&mut worker, undo);
        assert_eq!(contents(&mut worker), text);
    }
}

/// A file that is gone did not change: the text says which of the two.
#[test]
fn a_save_to_a_file_that_is_gone_says_so() {
    let root = tempfile::tempdir().unwrap();
    let mut worker = with_awake(12);
    let inbox = listen(&mut worker);
    let tab = edited_and_asleep(&mut worker, root.path(), "file");
    fs::remove_file(root.path().join("file")).unwrap();
    worker.queue_save(tab, None).unwrap();
    saved(&mut worker);
    let message = told(&inbox).into_iter().find_map(|event| match event {
        // Its dialog offers no saved version.
        Event::Saved(id, SaveResult::Failed, message) if id == tab => Some(message),
        _ => None,
    });
    let expected = "file — file is gone from the disk. Your edits are still in this Tab. Save As \
                    writes them to a file.";
    assert_eq!(message.as_deref(), Some(expected));
    assert!(!root.path().join("file").exists());
}

/// C7: a sleeping tab keeps its edits when its file changes, and Save finds
/// out: it compares the file with the one the tab was opened from.
#[test]
fn a_save_from_a_sleeping_tab_finds_that_its_file_changed() {
    let root = tempfile::tempdir().unwrap();
    let mut worker = with_awake(12);
    let inbox = listen(&mut worker);
    let tab = edited_and_asleep(&mut worker, root.path(), "file");
    fs::write(root.path().join("file"), "theirs").unwrap();
    worker.queue_save(tab, None).unwrap();
    saved(&mut worker);
    let conflict = told(&inbox).into_iter().find_map(|event| match event {
        Event::Saved(id, SaveResult::Conflict(conflict), message) if id == tab => {
            Some((conflict, message))
        }
        _ => None,
    });
    let (conflict, message) = conflict.expect("a conflict");
    assert_eq!(
        message,
        "file — file changed on disk. Your edits are still in this Tab."
    );
    // What the dialog offers works on a tab that has fallen asleep meanwhile.
    assert_eq!(worker.put_to_sleep(&[tab]), 1);
    act(&mut worker, Action::OpenSavedVersion(conflict));
    until(&mut worker, "the saved version did not load", |worker| {
        !worker.tab.screen.loading
    });
    assert_eq!(contents(&mut worker), "theirs");
    worker.switch_tab(tab).unwrap();
    assert_eq!(contents(&mut worker), "mine file");
    let text = fs::read_to_string(root.path().join("file")).unwrap();
    assert_eq!(text, "theirs");
}

/// C8, C17: a tab that was not loaded says what is wrong with its file when it
/// is first shown, not before, and Retry loads it once it can be read.
#[test]
fn a_tab_that_cannot_be_loaded_says_so_when_it_is_shown() {
    let root = tempfile::tempdir().unwrap();
    let working = tempfile::tempdir().unwrap();
    let paths = ["missing", "binary", "last"].map(|name| root.path().join(name));
    let mut before = window(root.path(), working.path());
    for path in &paths {
        fs::write(path, "text").unwrap();
        before.open_and_switch(path).unwrap();
    }
    close(before);
    fs::remove_file(&paths[0]).unwrap();
    fs::write(&paths[1], b"\xff\xfe\xfd").unwrap();

    let mut worker = window(root.path(), working.path());
    let inbox = listen(&mut worker);
    for _ in 0..20 {
        assert!(worker.poll_background());
    }
    assert!(told(&inbox).is_empty(), "nobody has asked for them");
    for (path, reason) in [
        (&paths[0], "No such file"),
        (&paths[1], "Unsupported text encoding"),
    ] {
        let tab = worker.session_tab_at(path).unwrap();
        assert_eq!(worker.state(tab).unwrap().rest, Rest::NotLoaded);
        worker.switch_tab(tab).unwrap();
        until(&mut worker, "it did not fail", |worker| {
            !worker.tab.screen.loading
        });
        let failures: Vec<_> = told(&inbox)
            .into_iter()
            .filter_map(|event| match event {
                Event::TabOpenFailed(id, message) if id == tab => Some(message),
                _ => None,
            })
            .collect();
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(failures[0].contains(reason), "{failures:?}");
        let state = worker.state(tab).unwrap();
        assert!(state.open_failed && state.rest == Rest::Awake);
        let last = worker.session_tab_at(&paths[2]).unwrap();
        worker.switch_tab(last).unwrap();
        stays(&mut worker, tab, "it has nothing that could sleep");
        worker.switch_tab(tab).unwrap();

        fs::write(path, "readable").unwrap();
        act(&mut worker, Action::RetryRefresh(tab));
        until(&mut worker, "it did not load", |worker| {
            worker.tab.screen.document.is_some()
        });
        assert_eq!(contents(&mut worker), "readable");
    }
}

/// C10: a tab whose working files are damaged while it sleeps says so and
/// offers Retry, which reads the file from the disk. It never shows text that
/// is not the user's.
#[test]
fn a_tab_with_damaged_working_files_fails_and_loads_again() {
    type Damage = fn(&Path);
    let damages: [(&str, Damage); 3] = [
        ("shortened text", |folder| {
            let text = folder.join("text");
            let len = fs::metadata(&text).unwrap().len();
            let file = fs::File::options().write(true).open(&text).unwrap();
            file.set_len(len - 1).unwrap();
        }),
        ("no tree", |folder| {
            fs::remove_file(folder.join("tree")).unwrap()
        }),
        ("no folder", |folder| fs::remove_dir_all(folder).unwrap()),
    ];
    for (what, damage) in damages {
        let root = tempfile::tempdir().unwrap();
        let working = tempfile::tempdir().unwrap();
        let mut worker = window(root.path(), working.path());
        act(&mut worker, Action::New);
        let inbox = listen(&mut worker);
        let tab = edited_and_asleep(&mut worker, root.path(), "file");
        damage(&files_asleep(working.path()));
        // Twice: a failure must not be reported again by whatever looks at it.
        let other = shown(&worker);
        for _ in 0..2 {
            worker.switch_tab(tab).unwrap();
            for _ in 0..5 {
                worker.poll_background();
            }
        }
        let failures: Vec<_> = told(&inbox)
            .into_iter()
            .filter_map(|event| match event {
                Event::TabOpenFailed(id, message) if id == tab => Some(message),
                Event::Failure(message) | Event::OpenFailed(message) => Some(message),
                _ => None,
            })
            .collect();
        assert_eq!(
            failures,
            [format!("file: {}", Error::WorkingCopyLost)],
            "{what}"
        );
        assert!(worker.state(tab).unwrap().open_failed, "{what}");
        assert_eq!(worker.tab.screen.message, failures[0], "{what}");
        act(&mut worker, Action::RetryRefresh(tab));
        until(&mut worker, "it did not load", |worker| {
            worker.tab.screen.document.is_some()
        });
        assert_eq!(contents(&mut worker), "file", "{what}");
        assert!(!worker.tab.screen.modified, "{what}");
        worker.switch_tab(other).unwrap();
        can_sleep(&mut worker, tab, what);
    }
}

/// C10: a tab that cannot be woken for now says why, keeps everything, and is
/// woken by itself later.
#[test]
fn a_tab_that_cannot_be_woken_now_wakes_later() {
    let root = tempfile::tempdir().unwrap();
    let hold = Hold::failing(document::IoPoint::Read, libc::EIO);
    let mut worker = hold.editor();
    let tab = edited_and_asleep(&mut worker, root.path(), "file");
    let before = worker.state(tab).unwrap().screen.position;
    hold.arm();
    let error = worker.switch_tab(tab).unwrap_err().to_string();
    assert_eq!(shown(&worker), tab);
    assert_eq!(worker.tab.screen.message, error);
    assert!(asleep(&worker, tab));
    // Every tab has what it needs reserved, and no more: this checks it.
    assert!(worker.poll_background());
    assert!(asleep(&worker, tab), "it is not tried again at once");
    let due = worker.show_due.as_mut();
    *due.expect("it is tried again later") = Instant::now();
    assert!(worker.poll_background());
    assert!(!asleep(&worker, tab));
    assert_eq!(worker.tab.screen.message, READY);
    assert_eq!(contents(&mut worker), "mine file");
    assert_eq!(worker.tab.screen.position, before);
}

/// C10, C14: what the user does with the text of a tab that could not be woken
/// as it was shown wakes it, and works with all its carets. When it cannot be
/// woken now either, the user is told why, and nothing changes.
#[test]
fn an_action_wakes_the_tab_on_screen() {
    let root = tempfile::tempdir().unwrap();
    let hold = Hold::failing(document::IoPoint::Read, libc::EIO);
    let mut worker = hold.editor();
    let other = shown(&worker);
    let tab = file(&mut worker, root.path(), "file", "line\nline\n");
    act(&mut worker, Action::Insert("my ".into()));
    let typed: Action = Action::Insert("X".into());
    let undo = Action::Command(Command::Undo);
    let start = Action::Command(Command::Move(Movement::Start, false));
    for (action, text) in [
        (typed, "my Xline\nXline\n"),
        (undo, "line\nline\n"),
        (start, "my line\nline\n"),
    ] {
        // A second caret, at the start of the second line.
        worker.tab.screen.extra = vec![Position {
            anchor: 8,
            caret: 8,
        }]
        .into();
        let before = look(&mut worker);
        worker.switch_tab(other).unwrap();
        assert_eq!(worker.put_to_sleep(&[tab]), 1);
        hold.arm();
        let error = worker.switch_tab(tab).unwrap_err().to_string();
        hold.arm();
        let again = worker.action(action.clone()).unwrap_err().to_string();
        assert_eq!(again, error);
        assert_eq!(worker.tab.screen.message, error);
        assert!(asleep(&worker, tab));

        act(&mut worker, action.clone());
        assert!(!asleep(&worker, tab));
        assert_eq!(contents(&mut worker), text, "{action:?}");
        assert_ne!(worker.tab.screen.message, error);
        worker.check_awake();
        while contents(&mut worker) != before.text {
            let back = if text.contains('X') {
                Command::Undo
            } else {
                Command::Redo
            };
            command(&mut worker, back);
        }
    }
}

/// C10: an action that fails because its tab cannot be woken does not forget
/// the current match of a search either.
#[test]
fn an_action_that_cannot_wake_its_tab_keeps_the_current_match() {
    let root = tempfile::tempdir().unwrap();
    let hold = Hold::failing(document::IoPoint::Read, libc::EIO);
    let mut worker = hold.editor();
    let other = shown(&worker);
    let tab = file(&mut worker, root.path(), "file", "line\nline\n");
    start_search(&mut worker, Operation::Next, false);
    until(&mut worker, "nothing was found", |worker| {
        worker.search.status.current.is_some()
    });
    let found = worker.search.status.current.clone();
    worker.switch_tab(other).unwrap();
    assert_eq!(worker.put_to_sleep(&[tab]), 1);
    hold.arm();
    worker.switch_tab(tab).unwrap_err();

    worker.search.status.current = found;
    hold.arm();
    worker.action(Action::Insert("X".into())).unwrap_err();
    assert!(worker.search.status.current.is_some());
    act(&mut worker, Action::Insert("X".into()));
    assert!(worker.search.status.current.is_none());
}

/// Stage 04, C6: the memory for tabs is what bounds how many there can be. The
/// one that does not fit is refused, the others work, and closing some makes
/// room for others.
#[test]
fn tabs_are_refused_when_their_memory_is_used_up() {
    let root = tempfile::tempdir().unwrap();
    let mut options = OpenOptions::default();
    options.limits.tab_bytes = 2 << 20;
    let mut worker = window_with(root.path(), options);
    let path = |n: usize| root.path().join(format!("f{n}"));
    let add = |worker: &mut Coordinator, n: usize| {
        fs::write(path(n), format!("text {n}")).unwrap();
        worker.add_named(&path(n), false)
    };
    let (full, refused) = (0..)
        .find_map(|n| Some((n, add(&mut worker, n).err()?)))
        .unwrap();
    let limit = "Storage resource limit: memory for open tabs";
    assert_eq!(refused.to_string(), limit);
    assert!(full > 150, "{full}");
    assert_eq!(worker.session_tab_at(&path(full)), None);
    for n in [0, full / 2, full - 1] {
        let tab = worker.session_tab_at(&path(n)).unwrap();
        worker.switch_tab(tab).unwrap();
        assert_eq!(contents(&mut worker), format!("text {n}"));
    }
    for n in 1..=20 {
        let tab = worker.session_tab_at(&path(n)).unwrap();
        worker.remove_tab(tab).unwrap();
    }
    for n in full..full + 10 {
        add(&mut worker, n).unwrap();
    }
}

/// C10: when there is no room for another tab in use, or too many files are
/// open, the tabs that are not on screen go to sleep, and what was asked for
/// works.
#[test]
fn tabs_go_to_sleep_when_room_runs_out() {
    let root = tempfile::tempdir().unwrap();
    let mut options = OpenOptions::default();
    // Room for three tabs in use and what the resting ones need.
    options.limits.tab_bytes = 4 * TAB_CHARGE;
    let mut worker = window_with(root.path(), options);
    act(&mut worker, Action::New);
    for n in 0..6 {
        let path = root.path().join(format!("f{n}"));
        fs::write(&path, format!("text {n}")).unwrap();
        worker.add_named(&path, false).unwrap();
    }
    for n in [0, 1, 2, 3, 4, 5, 0, 1] {
        let path = root.path().join(format!("f{n}"));
        worker
            .switch_tab(worker.session_tab_at(&path).unwrap())
            .unwrap();
        until(&mut worker, "it did not load", |worker| {
            !worker.tab.screen.loading
        });
        assert_eq!(contents(&mut worker), format!("text {n}"));
    }
    assert!(worker.awake.len() <= 4, "{:?}", worker.awake);

    // One that is asleep and one that is not loaded, each with another tab
    // that is awake and not on screen.
    for loaded in [true, false] {
        let hold = Hold::failing(document::IoPoint::Read, libc::EMFILE);
        let root = tempfile::tempdir().unwrap();
        let options = OpenOptions {
            faults: Some(hold.clone()),
            ..OpenOptions::default()
        };
        let mut worker = window_with(root.path(), options);
        let inbox = listen(&mut worker);
        let left = file(&mut worker, root.path(), "left", "left");
        let path = root.path().join("wanted");
        let wanted = if loaded {
            let tab = file(&mut worker, root.path(), "wanted", "wanted");
            act(&mut worker, Action::New);
            assert_eq!(worker.put_to_sleep(&[tab]), 1);
            tab
        } else {
            act(&mut worker, Action::New);
            fs::write(&path, "wanted").unwrap();
            worker.add_named(&path, false).unwrap();
            worker.session_tab_at(&path).unwrap()
        };
        assert!(!asleep(&worker, left));
        hold.arm();
        worker.switch_tab(wanted).unwrap();
        until(&mut worker, "it did not load", |worker| {
            !worker.tab.screen.loading
        });
        assert!(!hold.armed.load(Ordering::Acquire));
        assert_eq!(contents(&mut worker), "wanted");
        assert!(asleep(&worker, left), "nothing went to sleep for it");
        let failed = |event| matches!(event, Event::TabOpenFailed(..) | Event::Failure(_));
        assert!(!inbox.try_iter().any(failed));
    }
}

/// C10: without its `view` file a tab has its text, its undo steps and its
/// caret, and says that the other carets are gone.
#[test]
fn a_tab_without_its_view_file_keeps_its_text_and_undo_steps() {
    let root = tempfile::tempdir().unwrap();
    for damaged in [false, true] {
        let working = tempfile::tempdir().unwrap();
        let mut worker = window(root.path(), working.path());
        act(&mut worker, Action::New);
        let inbox = listen(&mut worker);
        let other = shown(&worker);
        let tab = file(&mut worker, root.path(), "file", "one two\nthree\n");
        act(&mut worker, Action::Insert("zero ".into()));
        command(&mut worker, Command::Move(Movement::Down, false));
        let before = look(&mut worker);
        worker.switch_tab(other).unwrap();
        assert_eq!(worker.put_to_sleep(&[tab]), 1);
        let view = files_asleep(working.path()).join("view");
        if damaged {
            fs::write(&view, "nonsense").unwrap();
        } else {
            fs::remove_file(&view).unwrap();
        }
        worker.switch_tab(tab).unwrap();
        let notices: Vec<_> = told(&inbox)
            .into_iter()
            .filter_map(|event| match event {
                Event::Notice(message) => Some(message),
                Event::Failure(message) => panic!("{message}"),
                _ => None,
            })
            .collect();
        assert_eq!(
            notices,
            ["Restored file. Undo no longer knows where the carets were."]
        );
        let after = look(&mut worker);
        assert_eq!(after.text, before.text);
        assert_eq!(after.position, before.position);
        assert!(after.modified);
        command(&mut worker, Command::Undo);
        assert_eq!(contents(&mut worker), "one two\nthree\n");
        command(&mut worker, Command::Redo);
        assert_eq!(contents(&mut worker), before.text);
        act(&mut worker, Action::Insert("more ".into()));
        command(&mut worker, Command::Undo);
        assert_eq!(contents(&mut worker), before.text);
    }
}

/// C16: every caret of every undo step comes back, also with as many carets as
/// a tab can have.
#[test]
fn a_thousand_carets_in_forty_undo_steps_survive_a_sleep() {
    let root = tempfile::tempdir().unwrap();
    let mut worker = with_awake(12);
    let other = shown(&worker);
    let text = "line of text\n".repeat(1_000);
    let tab = file(&mut worker, root.path(), "file", &text);
    command(&mut worker, Command::SelectNextOccurrence);
    command(&mut worker, Command::SelectAllOccurrences);
    act(&mut worker, Action::Insert("typed ".into()));
    // As if the same had been typed 39 times more, which takes minutes here.
    let (steps, ..) = worker.tab.undo_views.parts();
    let (first, last) = steps[0].clone();
    for _ in 1..40 {
        worker.tab.undo_views.record(first.clone(), last.clone(), 0);
    }
    let before = look(&mut worker);
    assert!(before.extra.len() >= 999, "{}", before.extra.len());
    assert_eq!(before.undo_views.0.len(), 40);
    worker.switch_tab(other).unwrap();
    assert_eq!(worker.put_to_sleep(&[tab]), 1);
    assert!(worker.state(tab).unwrap().screen.extra.is_empty());
    assert_eq!(worker.state(tab).unwrap().undo_views.undoable(), 0);
    worker.switch_tab(tab).unwrap();
    assert_eq!(look(&mut worker), before);
}

/// A tab that the storage worker refuses to put to sleep is left alone for a
/// while: asking for every one of them in every turn would keep the window
/// from its work, for as long as the results of a Replace All are shown. When
/// nothing holds them any more they sleep, a few in each turn.
#[test]
fn tabs_that_are_held_are_not_asked_for_in_every_turn() {
    let root = tempfile::tempdir().unwrap();
    let mut worker = with_awake(12);
    let first = shown(&worker);
    let tabs: Vec<_> = (0..20)
        .map(|n| file(&mut worker, root.path(), &format!("f{n}"), "text"))
        .collect();
    worker.switch_tab(first).unwrap();
    worker.awake_limit = 100;
    let mut held = Vec::new();
    for &tab in &tabs {
        worker.need(tab).unwrap();
        let document = worker.state(tab).unwrap().screen.document.unwrap();
        held.push(worker.call(Request::Snapshot(document)).unwrap());
    }
    worker.awake_limit = 1;
    let turn = |worker: &mut Coordinator| {
        let asked = worker.counter;
        worker.rest_due = None;
        worker.rest_unused();
        worker.counter - asked
    };
    let asked: Vec<_> = (0..5).map(|_| turn(&mut worker)).collect();
    assert_eq!(asked, [8, 8, 4, 0, 0]);
    assert_eq!(worker.awake.len(), 21);

    held.clear();
    assert_eq!(turn(&mut worker), 0, "they are asked for again too soon");
    for &tab in &tabs {
        let state = worker.state_mut(tab).unwrap();
        state.refused = state.refused.map(|refused| refused - ASK_AGAIN);
    }
    let awake: Vec<_> = (0..4)
        .map(|_| {
            turn(&mut worker);
            worker.awake.len()
        })
        .collect();
    assert_eq!(awake, [13, 5, 1, 1]);
}

/// A tab that cannot be woken for a Replace All in the session is skipped with
/// the reason, and stays as it is.
#[test]
fn replace_all_skips_a_tab_that_cannot_be_woken() {
    let root = tempfile::tempdir().unwrap();
    let hold = Hold::failing(document::IoPoint::Read, libc::EIO);
    let mut worker = hold.editor();
    let untitled = shown(&worker);
    let tabs = ["a", "b"].map(|name| file(&mut worker, root.path(), name, "line"));
    // The first tab that the search comes to is the one that sleeps.
    worker.remove_tab(untitled).unwrap();
    assert_eq!(worker.put_to_sleep(&tabs[..1]), 1);
    hold.arm();
    start_replace_all(&mut worker, true);
    until(&mut worker, "Replace All did not end", |worker| {
        !worker.search.busy()
    });
    let outcomes = &worker.search.status.outcomes;
    let of = |tab| outcomes.iter().find(|outcome| outcome.tab == tab).unwrap();
    let error = io::Error::from_raw_os_error(libc::EIO);
    assert_eq!(of(tabs[0]).message, format!("Skipped: {error}"));
    assert_eq!((of(tabs[0]).count, of(tabs[1]).count), (0, 1));
    assert!(asleep(&worker, tabs[0]));
    for (tab, text) in tabs.into_iter().zip(["line", "row"]) {
        worker.switch_tab(tab).unwrap();
        assert_eq!(contents(&mut worker), text);
    }
}

/// Canceling a load leaves the tab as if nobody had asked for it, also when
/// the file has been read by then, and says that the load was canceled.
#[test]
fn a_canceled_load_leaves_the_tab_not_loaded() {
    let root = tempfile::tempdir().unwrap();
    let working = tempfile::tempdir().unwrap();
    let mut before = window(root.path(), working.path());
    for name in ["a", "b"] {
        file(&mut before, root.path(), name, "text");
    }
    close(before);
    for finished in [true, false] {
        let mut worker = window(root.path(), working.path());
        until(&mut worker, "it did not start", |worker| {
            worker.tab.screen.document.is_some() && worker.opening.is_none()
        });
        let tab = worker.session_tab_at(&root.path().join("a")).unwrap();
        assert_eq!(worker.state(tab).unwrap().rest, Rest::NotLoaded);
        let room = worker.service.headroom();
        worker.need(tab).unwrap();
        worker.poll_opens().unwrap();
        assert!(worker.opening.is_some());
        let deadline = crate::test_support::deadline();
        while finished && worker.completed_open.is_none() {
            assert!(Instant::now() < deadline);
            if let Some(completion) = worker.service.try_recv().unwrap() {
                worker.route_completion(completion);
            }
        }
        act(&mut worker, Action::CancelOpen(tab));
        // What the load reported before it was canceled is not shown.
        worker.poll_opens().unwrap();
        until(&mut worker, "the load did not end", |worker| {
            worker.opening.is_none()
        });
        let state = worker.state(tab).unwrap();
        assert_eq!(state.rest, Rest::NotLoaded);
        assert_eq!(state.screen.document, None);
        assert!(state.screen.preview.is_none());
        assert_eq!(state.screen.message, "Loading canceled");
        until(&mut worker, "it still has its document", |worker| {
            worker.service.headroom() == room
        });
        worker.switch_tab(tab).unwrap();
        until(&mut worker, "it did not load", |worker| {
            worker.tab.screen.document.is_some()
        });
        assert_eq!(contents(&mut worker), "text");
        let other = worker.session_tab_at(&root.path().join("b")).unwrap();
        worker.switch_tab(other).unwrap();
        close(worker);
    }
}

/// Canceling a load that a save waits for does nothing: the save could never
/// run, and every later one would wait behind it.
#[test]
fn a_load_that_a_save_waits_for_is_not_canceled() {
    let root = tempfile::tempdir().unwrap();
    let working = tempfile::tempdir().unwrap();
    let mut before = window(root.path(), working.path());
    for name in ["a", "b"] {
        file(&mut before, root.path(), name, "text");
    }
    close(before);
    let mut worker = window(root.path(), working.path());
    until(&mut worker, "it did not start", |worker| {
        worker.tab.screen.document.is_some() && worker.opening.is_none()
    });
    let shown = shown(&worker);
    let tab = worker.session_tab_at(&root.path().join("a")).unwrap();
    worker.queue_save(tab, None).unwrap();
    worker.poll_opens().unwrap();
    assert!(worker.opening.is_some());
    act(&mut worker, Action::CancelOpen(tab));
    assert!(worker.queued_for(tab));
    act(&mut worker, Action::Insert("my ".into()));
    worker.queue_save(shown, None).unwrap();
    until(&mut worker, "the saves did not end", |worker| {
        worker.saves.is_empty() && worker.saving.is_none()
    });
    assert_eq!(
        fs::read_to_string(root.path().join("b")).unwrap(),
        "my text"
    );
    assert!(worker.state(tab).unwrap().screen.document.is_some());
    close(worker);
}

/// A save of a tab whose file cannot be loaded ends, and holds up no other.
#[test]
fn a_save_of_a_tab_that_cannot_be_loaded_ends() {
    let root = tempfile::tempdir().unwrap();
    let working = tempfile::tempdir().unwrap();
    let mut before = window(root.path(), working.path());
    for name in ["a", "b"] {
        file(&mut before, root.path(), name, "text");
    }
    close(before);
    let mut worker = window(root.path(), working.path());
    until(&mut worker, "it did not start", |worker| {
        worker.tab.screen.document.is_some() && worker.opening.is_none()
    });
    let shown = shown(&worker);
    let path = root.path().join("a");
    let tab = worker.session_tab_at(&path).unwrap();
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    worker.queue_save(tab, None).unwrap();
    act(&mut worker, Action::Insert("my ".into()));
    worker.queue_save(shown, None).unwrap();
    until(&mut worker, "the saves did not end", |worker| {
        worker.saves.is_empty() && worker.saving.is_none()
    });
    assert_eq!(
        fs::read_to_string(root.path().join("b")).unwrap(),
        "my text"
    );
    assert!(worker.state(tab).unwrap().screen.document.is_none());
    close(worker);
}

/// C4: the window looks at the files of tabs that are awake and of no others,
/// however many tabs it has.
#[test]
fn files_of_resting_tabs_are_not_looked_at() {
    let root = tempfile::tempdir().unwrap();
    let mut worker = with_awake(2);
    worker.start_file_monitor().unwrap();
    for n in 0..6 {
        file(&mut worker, root.path(), &format!("f{n}"), "text");
    }
    for n in 6..12 {
        let path = root.path().join(format!("f{n}"));
        fs::write(&path, "text").unwrap();
        worker.add_named(&path, false).unwrap();
    }
    until(&mut worker, "too many are awake", |worker| {
        worker.awake.len() == 2
    });
    let watched = worker.watched_files();
    assert_eq!(watched.len(), 2);
    assert!(watched.iter().all(|file| worker.awake.contains(&file.tab)));
}

/// Everything that a tab keeps in memory while it rests is within what it has
/// reserved, also with a path as long as a path can be.
#[test]
fn an_idle_tab_costs_what_it_reserves() {
    let root = tempfile::tempdir().unwrap();
    let working = tempfile::tempdir().unwrap();
    let mut folder = root.path().to_owned();
    // Leave room for one more folder and the name of the file.
    let longest = usize::try_from(libc::PATH_MAX).unwrap() - 600;
    while folder.as_os_str().len() < longest {
        folder.push("d".repeat(200));
    }
    fs::create_dir_all(&folder).unwrap();
    for path in [root.path().join("short"), folder.join("long")] {
        fs::write(&path, "text").unwrap();
        let mut worker = window(root.path(), working.path());
        act(&mut worker, Action::New);
        let other = shown(&worker);
        worker.open_and_switch(&path).unwrap();
        let tab = shown(&worker);
        act(&mut worker, Action::Insert("typed ".into()));
        worker.switch_tab(other).unwrap();
        assert_eq!(worker.put_to_sleep(&[tab]), 1);
        let entry = worker.tabs.with_id(tab).unwrap();
        let state = entry.state.as_deref().unwrap();
        let shared = entry.shared.as_ref().unwrap();
        let text = |text: &Option<Arc<str>>| text.as_ref().map_or(0, |text| text.len());
        let own =
            |path: &Option<std::path::PathBuf>| path.as_ref().map_or(0, |path| path.capacity());
        let heap = [
            entry.label.len() + text(&entry.path_hint),
            // The list of tabs has a copy as well.
            2 * own(&state.screen.path) + own(&state.info.as_ref().unwrap().path),
            state.screen.message.capacity() + shared.heap_bytes(),
            size_of::<InputEpoch>() + document::RECORD_BYTES,
        ];
        let used = size_of::<Tab>() + size_of::<TabSummary>() + heap.iter().sum::<usize>();
        let reserved = entry.charge.bytes();
        assert!(used <= reserved, "{used} of {reserved}: {heap:?}");
        assert!(reserved < TAB_CHARGE);
    }
}

/// A tab is found by its ID wherever sorting, swapping and closing others have
/// put it, and not once it is closed.
#[test]
fn a_tab_is_found_by_its_id_wherever_it_is() {
    let root = tempfile::tempdir().unwrap();
    let mut worker = with_awake(2);
    for n in 0..8 {
        file(&mut worker, root.path(), &format!("f{n}"), "text");
    }
    let mut ids: Vec<_> = worker.tabs.iter().map(|tab| tab.id).collect();
    let check = |worker: &Coordinator, ids: &[TabId]| {
        let listed: Vec<_> = worker.tabs.iter().map(|tab| tab.id).collect();
        assert_eq!(listed, ids);
        for (place, id) in ids.iter().enumerate() {
            assert_eq!(worker.tabs.place(*id), Some(place));
            assert_eq!(worker.tabs.with_id(*id).unwrap().id, *id);
        }
    };
    check(&worker, &ids);
    worker.tabs.swap(1, 6);
    ids.swap(1, 6);
    check(&worker, &ids);
    worker.tabs.sort_by_key(|tab| tab.id.0 % 3);
    ids.sort_by_key(|id| id.0 % 3);
    check(&worker, &ids);
    for place in [0, 3, 5] {
        let closed = ids.remove(place);
        worker.remove_tab(closed).unwrap();
        check(&worker, &ids);
        assert!(worker.tabs.with_id(closed).is_none());
        assert!(worker.tabs.with_id_mut(closed).is_none());
    }
    ids.push(file(&mut worker, root.path(), "new", "text"));
    check(&worker, &ids);
}

/// Quit asks only about tabs that can have something to lose, so that it does
/// not take longer the more tabs rest.
#[test]
fn quit_passes_over_resting_tabs_without_changes() {
    let root = tempfile::tempdir().unwrap();
    let mut worker = with_awake(2);
    let inbox = listen(&mut worker);
    file(&mut worker, root.path(), "first", "text");
    let edited = edited_and_asleep(&mut worker, root.path(), "edited");
    for n in 0..4 {
        file(&mut worker, root.path(), &format!("f{n}"), "text");
    }
    let path = root.path().join("not loaded");
    fs::write(&path, "text").unwrap();
    worker.add_named(&path, false).unwrap();
    until(&mut worker, "too many are awake", |worker| {
        worker.awake.len() == 2
    });
    act(&mut worker, Action::Guard(After::Quit));
    let asked = told(&inbox).into_iter().find_map(|event| match event {
        Event::QuitTabs(_, tabs) => Some(tabs),
        _ => None,
    });
    let asked: Vec<_> = asked.unwrap().into_iter().map(|(id, _)| id).collect();
    let expected = worker.tabs.iter().map(|tab| tab.id);
    let expected: Vec<_> = expected
        .filter(|id| *id == edited || worker.awake.contains(id))
        .collect();
    assert_eq!(asked.len(), 3);
    assert_eq!(asked, expected);
}

/// Stage 04, C1: the files of a launch enter the saved list in one change and
/// in the order of the command line. A path that is named twice, or that is a
/// tab already, has one tab, and a missing file keeps no other one out.
#[test]
fn the_files_of_a_launch_are_added_together() {
    let root = tempfile::tempdir().unwrap();
    let path = |name: &str| root.path().join(name);
    for name in ["a", "b", "c", "d"] {
        fs::write(path(name), name).unwrap();
    }
    let labels = |worker: &Coordinator| -> Vec<String> {
        let files = worker.tabs.iter().filter(|tab| tab.path_hint.is_some());
        files.map(|tab| tab.label.to_string()).collect()
    };
    let working = root.path().join("work");
    fs::create_dir(&working).unwrap();
    let mut first = window(root.path(), &working);
    first.start(root.path().into(), vec![path("c")]);
    assert_eq!(labels(&first), ["c"]);
    close(first);

    let mut worker = window(root.path(), &working);
    let generation = |worker: &Coordinator| {
        let shared = worker.shared.as_ref().unwrap();
        let view = shared
            .profile()
            .call(|registry| registry.snapshot(None, None));
        view.unwrap().unwrap().generation
    };
    let before = generation(&worker);
    let named = ["d", "b", "missing", "c", "b", "a"].map(PathBuf::from);
    worker.start(root.path().into(), named.into());
    assert_eq!(generation(&worker), before + 1);
    assert_eq!(labels(&worker), ["c", "d", "b", "missing", "a"]);
    for tab in worker.tabs.iter() {
        let state = worker.state(tab.id).unwrap();
        let missing = &*tab.label == "missing";
        assert_eq!(state.open_failed, missing, "{}", tab.label);
    }
    let missing = worker.tabs.iter().find(|tab| &*tab.label == "missing");
    let message = &worker.state(missing.unwrap().id).unwrap().screen.message;
    assert!(message.contains("No such file"), "{message}");
    close(worker);
}

/// Stage 04: `ede *` in a folder of pictures. Each one says for itself that it can not be
/// opened, and the first file with text is on screen, however many come before it. Shown
/// one inside the other, they kept their places among the requests, so that from the 15th
/// on nothing was opened any more, and with several hundred the stack was full.
#[test]
fn a_launch_passes_over_files_that_can_not_be_opened() {
    const PICTURES: usize = 300;
    for has_profile in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let working = root.path().join("work");
        fs::create_dir(&working).unwrap();
        let picture = |n| {
            (
                format!("a{n:03}.png"),
                b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec(),
            )
        };
        let text = |n| (format!("text{n}.txt"), format!("text {n}\n").into_bytes());
        let files = (0..PICTURES).map(picture).chain((0..3).map(text));
        let mut paths = Vec::new();
        for (name, bytes) in files {
            paths.push(root.path().join(name));
            fs::write(paths.last().unwrap(), bytes).unwrap();
        }
        let mut worker = if has_profile {
            window(root.path(), &working)
        } else {
            coordinator(OpenOptions::default())
        };
        worker.start(root.path().into(), paths);
        until(&mut worker, "no text on screen", |worker| {
            worker.tab.screen.path.is_some() && worker.tab.screen.document.is_some()
        });
        let shown = worker.tab.screen.path.clone().unwrap();
        assert!(shown.ends_with("text0.txt"), "{shown:?}");
        let named: Vec<_> = worker
            .tabs
            .iter()
            .filter(|tab| tab.path_hint.is_some())
            .collect();
        // Without a profile those that failed are gone.
        let pictures = if has_profile { PICTURES } else { 0 };
        assert_eq!(named.len(), pictures + 3);
        for tab in named {
            let state = worker.state(tab.id).unwrap();
            let is_text = tab.label.starts_with("text");
            let message = &state.screen.message;
            assert_eq!(state.open_failed, !is_text, "{}: {message}", tab.label);
            assert!(is_text || message.contains("binary"), "{message}");
        }
        close(worker);
    }
}
