//! Find and Replace All in a session with thousands of tabs.

use super::{
    results::{PAGE_SIZE, Row},
    *,
};
use crate::{
    editor::{
        session::Rest,
        shared::{MoveRequest, Shared},
        tests::{contents, coordinator},
    },
    recovery::Id,
};
use std::{
    fs,
    sync::mpsc::{Receiver, sync_channel},
};

/// These tabs have unsaved changes and are asleep.
const CHANGED: Range<usize> = 100..150;

/// These have been visited after them.
pub(super) const VISITED: Range<usize> = 160..172;

/// What the search looks for.
pub(super) const TEXT: &str = "needle";

/// Files of a session, and a window that has them all open.
pub(super) struct Many {
    pub(super) root: tempfile::TempDir,
    pub(super) worker: Coordinator,
    events: Receiver<Event>,
    /// The tabs with files, in their order.
    pub(super) tabs: Vec<TabId>,
    /// The most files that were open at a time ([`Self::poll`]).
    most: usize,
}

/// A window on a profile of its own in `root`, that keeps its working files
/// there too, with at most `awake` tabs awake.
pub(super) fn window(root: &Path, awake: usize) -> (Coordinator, Receiver<Event>) {
    let mut options = OpenOptions {
        working_directory: Some(root.join("work")),
        ..OpenOptions::default()
    };
    options.limits.awake_tabs = awake;
    fs::create_dir_all(root.join("work")).unwrap();
    let mut window = coordinator(options);
    let (events, seen) = sync_channel(4_096);
    window.events = events;
    // These tests type into a tab right after they switched to it. A busy
    // machine can take longer to load it than a user is kept waiting.
    window.load_wait = crate::test_support::timeout();
    let profile = crate::recovery::Options {
        root: root.join("state"),
        ..Default::default()
    };
    window.shared = Some(Shared::new(profile).unwrap());
    window.attach_startup(false, None).unwrap();
    (window, seen)
}

/// The matches of the file or tab number `n`: two in some, in most none.
fn text(n: usize) -> String {
    if n % 100 == 7 {
        format!("line {n}\na {TEXT} here\nand\n  a {TEXT} there\n")
    } else {
        format!("line {n}\n")
    }
}

/// Files with a match that are searched like any other when they are open: too
/// large to be searched where it is, hidden, and in a folder for Git.
const SPECIAL: [&str; 3] = ["large.txt", ".env", ".git/config"];

/// Files that ede cannot open, though they have the text.
const UNOPENABLE: [&str; 2] = ["zero.bin", "latin.txt"];

/// Write the files of a session with `count` tabs.
fn write_files(root: &Path, count: usize) -> Vec<PathBuf> {
    fs::create_dir_all(root.join(".git")).unwrap();
    let mut large = "some text to fill it\n".repeat((17 << 20) / 21);
    large.push_str(TEXT);
    fs::write(root.join(SPECIAL[0]), large).unwrap();
    fs::write(root.join(SPECIAL[1]), format!("A={TEXT}\n")).unwrap();
    fs::write(root.join(SPECIAL[2]), format!("[{TEXT}]\n")).unwrap();
    fs::write(root.join(UNOPENABLE[0]), format!("{TEXT}\0{TEXT}")).unwrap();
    fs::write(
        root.join(UNOPENABLE[1]),
        [TEXT.as_bytes(), b"\xff\n"].concat(),
    )
    .unwrap();
    let odd = SPECIAL.into_iter().chain(UNOPENABLE);
    let mut paths: Vec<PathBuf> = odd.map(|name| root.join(name)).collect();
    for n in paths.len()..count {
        let path = root.join(format!("{n:04}.txt"));
        fs::write(&path, text(n)).unwrap();
        paths.push(path);
    }
    paths
}

impl Many {
    /// What `worker` has open in `root`.
    pub(super) fn of(
        root: tempfile::TempDir,
        worker: Coordinator,
        events: Receiver<Event>,
        tabs: Vec<TabId>,
    ) -> Self {
        Self {
            root,
            worker,
            events,
            tabs,
            most: 0,
        }
    }

    /// A session with `count` files, of which `awake` can be awake.
    pub(super) fn new(count: usize, awake: usize) -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("files")).unwrap();
        let paths = write_files(&root.path().join("files"), count);
        let (mut worker, events) = window(root.path(), awake);
        worker.add_files(paths.clone());
        let open = worker.session_files();
        let tabs: Vec<_> = paths.iter().map(|path| open[path.as_os_str()]).collect();
        let mut many = Self {
            root,
            worker,
            events,
            tabs,
            most: 0,
        };
        for n in CHANGED {
            many.worker.switch_tab(many.tabs[n]).unwrap();
            let more = if n % 7 == 0 { TEXT } else { "more" };
            let insert = Action::Insert(format!("{more} text\n"));
            many.worker.action(insert).unwrap();
        }
        for n in VISITED {
            many.worker.switch_tab(many.tabs[n]).unwrap();
        }
        many
    }

    pub(super) fn poll(&mut self) {
        self.worker.poll_background();
        self.most = self.most.max(self.open_files());
    }

    /// Run the editor until `done` holds.
    pub(super) fn until(&mut self, what: &str, done: impl Fn(&Coordinator) -> bool) {
        let deadline = crate::test_support::deadline();
        while !done(&self.worker) {
            assert!(Instant::now() < deadline, "{what}");
            self.poll();
            thread::yield_now();
        }
    }

    /// How many files this session has open. Other tests run at the same time,
    /// so only those in its folder count, on systems that can tell.
    fn open_files(&self) -> usize {
        let Ok(open) = fs::read_dir("/proc/self/fd") else {
            return 0;
        };
        let targets = open.filter_map(|entry| fs::read_link(entry.ok()?.path()).ok());
        targets
            .filter(|target| target.starts_with(self.root.path()))
            .count()
    }

    /// The folders of documents that have working files.
    pub(super) fn working_folders(&self) -> usize {
        fn below(folder: &Path) -> usize {
            let entries = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap());
            let folders = entries.filter(|entry| entry.file_type().unwrap().is_dir());
            folders.map(|entry| 1 + below(&entry.path())).sum()
        }
        below(&self.root.path().join("work"))
    }

    pub(super) fn rest(&self, n: usize) -> Rest {
        self.worker.state(self.tabs[n]).unwrap().rest
    }

    fn count(&self, rest: Rest) -> usize {
        (0..self.tabs.len())
            .filter(|n| self.rest(*n) == rest)
            .count()
    }

    pub(super) fn search(&mut self, operation: Operation) {
        self.start(operation);
        self.settle();
    }

    pub(super) fn start(&mut self, operation: Operation) {
        let request = request(operation);
        self.worker.action(Action::Search(request)).unwrap();
    }

    /// Run the editor until the search has ended. How long hundreds of files
    /// take depends on the machine, so this gives up only when no match is
    /// processed within the time for a wait. After a Replace All all files are looked
    /// at once more, and then each of those counts.
    pub(super) fn settle(&mut self) {
        let mut done = (0, 0, 0);
        let mut deadline = crate::test_support::deadline();
        while self.worker.search.busy() || self.worker.search.scanning() {
            let status = &self.worker.search.status;
            let now = (status.processed, status.changed, status.outcomes.len());
            if now != done {
                done = now;
                deadline = crate::test_support::deadline();
            }
            assert!(
                Instant::now() < deadline,
                "the search did not go on after {} matches, {} changed tabs and {} others",
                done.0,
                done.1,
                done.2,
            );
            self.poll();
            thread::yield_now();
        }
        self.poll();
    }

    /// The rows from `start` on, as many as one page has.
    fn page(&mut self, start: u64) -> Vec<Row> {
        let generation = self.worker.search.status.rows.generation;
        self.worker
            .action(Action::SearchPage(PageRequest {
                generation,
                start,
                jump: None,
                navigation: None,
            }))
            .unwrap();
        self.until("the page was not drawn", |worker| {
            let rows = &worker.search.status.rows;
            rows.start == start && !rows.page.is_empty() || rows.error.is_some()
        });
        assert_eq!(self.worker.search.status.rows.error, None);
        self.worker.search.status.rows.page.clone()
    }

    /// Every row of the list, scrolled from its first to its last.
    pub(super) fn rows(&mut self) -> Vec<(String, u64, u64, String)> {
        let count = self.worker.search.status.rows.count;
        let mut rows = Vec::new();
        for start in (0..count).step_by(PAGE_SIZE) {
            rows.extend(self.page(start));
        }
        assert_eq!(rows.len() as u64, count);
        let shown = |row: &Row| format!("{}[{}]{}", row.before, row.matched, row.after);
        rows.iter()
            .map(|row| {
                let label = self.worker.label_of(row.tab).to_string();
                (label, row.line, row.column, shown(row))
            })
            .collect()
    }

    /// The matches of each tab with a file, and what is said of it.
    pub(super) fn outcomes(&self) -> Vec<(u64, &str)> {
        let outcomes = self.worker.search.status.outcomes.iter();
        let outcomes: HashMap<TabId, _> = outcomes
            .map(|outcome| (outcome.tab, (outcome.count, outcome.message.as_str())))
            .collect();
        self.tabs.iter().map(|tab| outcomes[tab]).collect()
    }

    /// The numbers of the tabs that have the text.
    fn matching(&self) -> impl Iterator<Item = usize> {
        (0..self.tabs.len()).filter(|n| {
            *n < SPECIAL.len()
                || *n >= SPECIAL.len() + UNOPENABLE.len()
                    && (n % 100 == 7 || CHANGED.contains(n) && n % 7 == 0)
        })
    }

    /// Whether tab `n` has unsaved changes.
    pub(super) fn modified(&self, n: usize) -> bool {
        let state = self.worker.state(self.tabs[n]).unwrap();
        state.info.as_ref().is_some_and(|info| info.dirty)
    }

    /// The text of tab `n`, which is shown for it.
    pub(super) fn contents(&mut self, n: usize) -> String {
        self.worker.switch_tab(self.tabs[n]).unwrap();
        contents(&mut self.worker)
    }

    pub(super) fn undo(&mut self) {
        let undo = Action::Command(Command::Undo);
        self.worker.action(undo).unwrap();
    }

    pub(super) fn failures(&self) -> Vec<Event> {
        let events = self.events.try_iter();
        events
            .filter(|event| matches!(event, Event::Failure(_) | Event::OpenFailed(_)))
            .collect()
    }
}

pub(super) fn request(operation: Operation) -> SearchRequest {
    SearchRequest {
        replacement_scope: None,
        navigation: None,
        query: Query {
            literal: TEXT.into(),
            ..Query::default()
        },
        replacement: "thread".into(),
        all: true,
        operation,
        browse: true,
        expected: None,
        folder: None,
        count: None,
    }
}

/// A search leaves tabs as they are, whether they sleep or are not loaded, and
/// finds what it would find with all of them awake.
#[test]
fn a_search_reads_tabs_that_rest_as_they_are() {
    let mut all = Many::new(300, 400);
    for tab in all.tabs.clone() {
        all.worker.need(tab).unwrap();
        while all.worker.loads_file(tab) {
            all.worker.poll_background();
        }
    }
    assert_eq!(all.count(Rest::Awake), 300);
    all.search(Operation::First);
    let mut many = Many::new(300, 12);
    many.until("they did not sleep", |worker| worker.awake.len() <= 12);
    let folders = many.working_folders();
    many.search(Operation::First);
    // Only the large file was loaded for it.
    assert_eq!(many.working_folders(), folders + 1);
    assert_eq!(many.rows(), all.rows());
    let counts = |many: &Many| -> Vec<u64> {
        let outcomes = many.outcomes();
        outcomes.iter().map(|(count, _)| *count).collect()
    };
    assert_eq!(counts(&many), counts(&all));
}

#[test]
fn a_search_goes_through_thousands_of_tabs() {
    let mut many = Many::new(2_000, 12);
    many.until("they did not sleep", |worker| worker.awake.len() <= 12);
    assert_eq!(many.count(Rest::Asleep), CHANGED.len());
    assert!(many.failures().is_empty());
    let folders = many.working_folders();
    many.most = 0;
    many.search(Operation::First);

    let outcomes = many.outcomes();
    let found = (0..2_000).filter(|n| outcomes[*n].0 != 0);
    let found: Vec<_> = found.collect();
    assert_eq!(found, many.matching().collect::<Vec<_>>());
    let complete = outcomes.iter().filter(|outcome| outcome.1 == "Complete");
    assert_eq!(complete.count(), 2_000 - UNOPENABLE.len());
    let total: u64 = outcomes.iter().map(|outcome| outcome.0).sum();
    // The rows are those of the tabs with a match, in the order of the tabs.
    let rows = many.rows();
    assert_eq!(rows.len() as u64, total);
    let mut labels: Vec<_> = rows.iter().map(|row| row.0.clone()).collect();
    labels.dedup();
    let label = |n: usize| many.worker.label_of(many.tabs[n]).to_string();
    assert_eq!(labels, found.into_iter().map(label).collect::<Vec<_>>());
    assert!(rows.iter().all(|row| row.3.contains("[needle]")));

    // Only the large file was loaded for it.
    assert_eq!(many.working_folders(), folders + 1);
    for n in SPECIAL.len()..SPECIAL.len() + UNOPENABLE.len() {
        assert_eq!(many.rest(n), Rest::NotLoaded);
        assert!(!many.worker.state(many.tabs[n]).unwrap().open_failed);
    }
    assert!(many.failures().is_empty());
    many.until("the large file stays awake", |worker| {
        worker.awake.len() <= 12
    });
    assert_eq!(many.count(Rest::Asleep), CHANGED.len() + 1);
    assert!(many.most < 100, "{} files were open", many.most);
}

/// Replace All loads and wakes only the tabs that have a match. It changes each
/// in one step of undo, and lets them sleep, also while the result list is open.
#[test]
fn replace_all_changes_only_tabs_with_a_match() {
    let mut many = Many::new(2_000, 12);
    many.until("they did not sleep", |worker| worker.awake.len() <= 12);
    let matching: Vec<_> = many.matching().collect();
    assert_eq!(matching.len(), 30);
    let unread = many.count(Rest::NotLoaded);
    let loaded = matching
        .iter()
        .filter(|n| many.rest(**n) == Rest::NotLoaded);
    let loaded = loaded.count();
    many.search(Operation::First);
    // The first match, in a tab of its own, is on the screen now.
    many.most = 0;
    many.search(Operation::ReplaceAll);

    let status = &many.worker.search.status;
    assert_eq!(status.changed, 30);
    assert_eq!(status.rows.count, status.processed);
    assert_eq!(many.count(Rest::NotLoaded), unread - loaded);
    for n in 0..2_000 {
        let changed = matching.contains(&n) || CHANGED.contains(&n);
        assert_eq!(many.modified(n), changed, "tab {n}");
    }
    many.until("the changed tabs stay awake", |worker| {
        worker.awake.len() <= 12
    });
    let rows = many.rows();
    assert!(rows.iter().all(|row| row.3.contains("[needle]")));
    let page = &many.worker.search.status.rows.page;
    assert!(page.iter().all(|row| row.change == Some("Replaced")));
    assert!(many.worker.awake.len() <= 12, "drawing the list woke tabs");
    assert!(many.most < 100, "{} files were open", many.most);

    for n in matching {
        let after = many.contents(n);
        many.undo();
        let before = contents(&mut many.worker);
        let label = many.worker.label_of(many.tabs[n]);
        let listed = rows.iter().filter(|row| *row.0 == *label);
        assert_eq!(before.matches(TEXT).count(), listed.count());
        assert!(after == before.replace(TEXT, "thread"), "tab {n}");
        assert_eq!(many.modified(n), CHANGED.contains(&n), "tab {n}");
    }
    assert!(many.failures().is_empty());
}

/// A canceled Replace All says what it has done, and does no more.
#[test]
fn a_canceled_replace_all_leaves_the_other_tabs() {
    let mut many = Many::new(600, 12);
    many.start(Operation::ReplaceAll);
    many.until("nothing was replaced", |worker| {
        worker.search.status.changed >= 3
    });
    many.worker.action(Action::CancelSearch).unwrap();
    many.settle();
    let status = &many.worker.search.status;
    let (changed, processed) = (status.changed, status.processed);
    let message = format!("Cancelled; {processed} processed; {changed} changed documents");
    assert_eq!(status.message, message);
    let matching: Vec<_> = many.matching().collect();
    assert!((3..=4).contains(&changed) && matching.len() > 10);
    let outcomes = many.outcomes();
    let of = |n: &usize| outcomes[*n].1.starts_with("Replaced");
    let done: Vec<_> = matching.iter().copied().filter(of).collect();
    assert_eq!(done, matching[..changed]);
    for n in &matching[changed..] {
        assert_eq!(outcomes[*n], (0, "Unprocessed"));
        assert_eq!(many.modified(*n), CHANGED.contains(n), "tab {n}");
    }
}

/// The session of a folder with `open` files open and `closed` that are not,
/// which all have a match.
fn folder(open: usize, closed: usize) -> Many {
    let root = tempfile::tempdir().unwrap();
    let files = root.path().join("files");
    fs::create_dir(&files).unwrap();
    let paths = (0..open + closed).map(|n| {
        let path = files.join(format!("{n:04}.txt"));
        fs::write(&path, format!("{TEXT} {n}\n")).unwrap();
        path
    });
    let paths: Vec<_> = paths.collect();
    let (mut worker, events) = window(root.path(), 12);
    worker.add_files(paths[..open].to_vec());
    let named = worker.session_files();
    let tabs = paths[..open].iter().map(|path| named[path.as_os_str()]);
    Many {
        tabs: tabs.collect(),
        root,
        worker,
        events,
        most: 0,
    }
}

impl Many {
    /// The session of a folder with `count` files, which all have a match and have been
    /// shown once, in their order. All but the last `awake` of them sleep.
    pub(super) fn visited(count: usize, awake: usize) -> Self {
        let mut many = folder(count, 0);
        many.worker.awake_limit = awake;
        many.worker.start_file_monitor().unwrap();
        for n in 0..count {
            many.show(n);
        }
        many.until("they did not sleep", |worker| worker.awake.len() <= awake);
        many
    }

    /// Replace all in the tabs and the other files of the folder.
    fn replace_folder(&mut self) {
        self.replace_folder_with("thread", |_| ());
    }

    /// The same with this replacement. `meanwhile` is what happens after the
    /// count, before the user confirms it.
    fn replace_folder_with(&mut self, replacement: &str, meanwhile: impl FnOnce(&mut Self)) {
        self.search_folder(Operation::List, Some(1), replacement);
        meanwhile(self);
        self.search_folder(Operation::ReplaceAll, None, replacement);
    }

    pub(super) fn search_folder(
        &mut self,
        operation: Operation,
        count: Option<u64>,
        replacement: &str,
    ) {
        let request = self.folder_request(operation, count, replacement);
        self.worker.action(Action::Search(request)).unwrap();
        self.settle();
    }

    /// Replace all after a count, for the tabs in `scope` as the window names them.
    fn replace_folder_in(&mut self, scope: Option<ReplacementScope>, replacement: &str) {
        let request = SearchRequest {
            replacement_scope: scope,
            ..self.folder_request(Operation::ReplaceAll, None, replacement)
        };
        self.worker.action(Action::Search(request)).unwrap();
        self.settle();
    }

    fn folder_request(
        &self,
        operation: Operation,
        count: Option<u64>,
        replacement: &str,
    ) -> SearchRequest {
        let folder = Scope {
            root: self.root.path().join("files"),
            show_hidden: false,
            server: None,
        };
        let mut request = SearchRequest {
            folder: Some(folder),
            count,
            replacement: replacement.into(),
            ..request(operation)
        };
        request.query.match_case = false;
        request
    }

    /// What the last Replace All says about tab `n`.
    pub(super) fn replaced(&self, n: usize) -> Option<(u64, &str)> {
        let mut outcomes = self.worker.search.status.replacement_outcomes.iter();
        let outcome = outcomes.find(|outcome| outcome.tab == self.tabs[n]);
        outcome.map(|outcome| (outcome.count, outcome.message.as_str()))
    }

    /// Leave room for only `left` more tabs with unsaved changes.
    fn fill_claims(&mut self, left: usize) {
        self.worker.fill_claims(self.tabs[0], left);
    }
}

/// Files that are not open become tabs, as many as there are.
#[test]
fn replace_all_opens_hundreds_of_files() {
    let mut many = folder(100, 400);
    many.replace_folder();
    let status = &many.worker.search.status;
    assert_eq!(status.rows.error, None);
    assert_eq!((status.changed, status.processed), (500, 500));
    assert!(status.notices.is_empty(), "{:?}", status.notices);
    let mut files: Vec<_> = many.worker.session_files().into_iter().collect();
    files.sort_unstable_by_key(|(path, _)| *path);
    assert_eq!(files.len(), 500);
    many.tabs = files.into_iter().map(|(_, tab)| tab).collect();
    assert!((0..500).all(|n| many.modified(n)));
    many.until("the changed tabs stay awake", |worker| {
        worker.awake.len() <= 12
    });
    assert_eq!(many.count(Rest::NotLoaded), 0);
    many.most = many.open_files();
    let rows = many.rows();
    for n in [0, 99, 100, 499] {
        let label = many.worker.label_of(many.tabs[n]);
        let row = rows.iter().find(|row| *row.0 == *label).unwrap();
        assert_eq!(row.3, format!("[needle] {n}"));
        assert_eq!(many.contents(n), format!("thread {n}\n"));
    }
    assert!(many.most < 100, "{} files were open", many.most);
}

/// A Replace All that would leave more tabs with unsaved changes than one
/// window can have changes nothing.
#[test]
fn replace_all_counts_the_tabs_that_it_changes() {
    let refusal = "Too many files: 10 would be changed, 8 more can hold unsaved changes. \
                   Save tabs or narrow the search.";
    for closed in [0, 6] {
        // One tab more has unsaved changes already, so it does not count.
        let mut many = folder(11 - closed, closed);
        many.worker.switch_tab(many.tabs[0]).unwrap();
        let insert = Action::Insert("more ".into());
        many.worker.action(insert).unwrap();
        many.fill_claims(8);
        let tabs = many.worker.tabs.len();
        many.replace_folder();
        let status = &many.worker.search.status;
        assert_eq!(status.message, refusal);
        assert_eq!(status.rows.error.as_deref(), Some(refusal));
        assert_eq!((status.changed, status.processed), (0, 0));
        assert_eq!(many.worker.tabs.len(), tabs, "no file was opened");
        assert!((1..many.tabs.len()).all(|n| !many.modified(n)));
        assert_eq!(many.contents(0), format!("more {TEXT} 0\n"));

        // Four have no match any more, so it would change six of them.
        for n in 7..11 {
            let file = many.root.path().join(format!("files/{n:04}.txt"));
            fs::write(file, "nothing\n").unwrap();
        }
        many.replace_folder();
        let status = &many.worker.search.status;
        assert_eq!(status.rows.error, None);
        assert_eq!((status.changed, status.processed), (7, 7));
    }
}

/// A file that has other matches than the search found in it is named, also
/// when it is in a tab: one that is not loaded shows nothing of the change.
#[test]
fn replace_all_names_the_tabs_whose_files_changed() {
    let mut many = Many::new(300, 12);
    many.until("they did not sleep", |worker| worker.awake.len() <= 12);
    many.search(Operation::First);
    let changed = [205, 206, 207];
    assert_eq!(changed.map(|n| many.outcomes()[n].0), [0, 0, 2]);
    assert!(changed.iter().all(|n| many.rest(*n) == Rest::NotLoaded));
    let file = |n: usize| many.root.path().join(format!("files/{n:04}.txt"));
    fs::write(file(205), format!("{TEXT}\n")).unwrap();
    fs::write(file(206), "nothing, as before\n").unwrap();
    fs::write(file(207), format!("{TEXT} {TEXT} {TEXT}\n")).unwrap();
    // One that could not be opened had no matches to tell of.
    let opens_now = SPECIAL.len();
    let name = UNOPENABLE[0];
    let unopenable = many.root.path().join("files").join(name);
    fs::write(unopenable, format!("{TEXT}\n")).unwrap();
    many.search(Operation::ReplaceAll);

    assert_eq!(changed.map(|n| many.replaced(n).unwrap().0), [1, 0, 3]);
    assert_eq!(many.replaced(opens_now), Some(LEFT_OUT));
    assert_eq!(
        many.worker.search.status.notices,
        [
            "0205.txt changed since the search: replaced 1 of 0 matches",
            "0207.txt changed since the search: replaced 3 of 2 matches",
        ]
    );
    assert_eq!(many.contents(207), "thread thread thread\n");
    assert_eq!(many.contents(opens_now), format!("{TEXT}\n"));
    assert!(!many.modified(opens_now));

    // The list has what is there now, and so nothing differs from it.
    assert_eq!(many.outcomes()[opens_now], (1, "Complete"));
    many.search(Operation::ReplaceAll);
    assert_eq!(many.worker.search.status.notices, [""; 0]);
    assert!(many.modified(opens_now));
}

/// What a Replace All says about a tab that the search could not read.
const LEFT_OUT: (u64, &str) = (0, super::NOT_READ);

/// The user confirms a number of matches. Those of a file that could not be
/// opened for the search are not among them, so they stay, whether the file is
/// read where it is by then, has to be loaded for that, or is open.
#[test]
fn replace_all_leaves_what_was_not_counted() {
    let small = format!("{TEXT} at last\n");
    let large = format!(
        "{}{TEXT}\n",
        "some text to fill it\n".repeat((17 << 20) / 21)
    );
    for text in [&small, &large] {
        for (is_open, is_scarce) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut many = folder(2, 1);
            let file = many.root.path().join("files/0001.txt");
            fs::write(&file, format!("{TEXT}\0")).unwrap();
            if is_scarce {
                // Every tab is looked at first then.
                many.fill_claims(2);
            }
            many.replace_folder_with("thread", |many| {
                let (_, counts) = many.worker.search.status.counted.unwrap();
                assert!(counts.complete);
                assert_eq!((counts.tab_matches, counts.file_matches), (1, 1));
                fs::write(&file, text).unwrap();
                if is_open {
                    many.worker.switch_tab(many.tabs[1]).unwrap();
                    let tab = many.tabs[1];
                    many.until("it was not loaded", |worker| !worker.loads_file(tab));
                }
            });
            let case = format!("{} bytes, open: {is_open}, scarce: {is_scarce}", text.len());
            let status = &many.worker.search.status;
            assert_eq!(status.rows.error, None, "{case}");
            assert_eq!((status.changed, status.processed), (2, 2), "{case}");
            assert_eq!(many.replaced(1), Some(LEFT_OUT), "{case}");
            assert!(many.modified(0) && !many.modified(1), "{case}");
            assert!(many.contents(1) == **text, "{case}");
        }
    }
}

/// A match that is the replacement already stays as it is. It counts as one, and
/// its tab needs no room among those with unsaved changes.
#[test]
fn replace_all_needs_room_only_for_what_changes() {
    let write = |many: &Many, n: usize, text: &str| {
        fs::write(many.root.path().join(format!("files/{n:04}.txt")), text).unwrap();
    };
    for is_awake in [false, true] {
        let mut many = folder(3, 2);
        write(&many, 1, "NEEDLE and needle\n");
        for n in [0, 2, 3, 4] {
            write(&many, n, "needle needle\n");
        }
        if is_awake {
            for n in 0..3 {
                many.worker.switch_tab(many.tabs[n]).unwrap();
            }
        }
        many.fill_claims(1);
        many.replace_folder_with(TEXT, |_| ());
        let status = &many.worker.search.status;
        assert_eq!(status.rows.error, None, "{}", status.message);
        assert_eq!((status.changed, status.processed), (1, 10));
        assert!(status.notices.is_empty(), "{:?}", status.notices);
        assert_eq!(many.replaced(0), Some((2, UNCHANGED)));
        assert_eq!(many.replaced(2), Some((2, UNCHANGED)));
        assert!(!many.modified(0) && many.modified(1) && !many.modified(2));
        assert_eq!(many.contents(1), "needle and needle\n");

        // A file that is not open and has one other match needs room as well.
        let mut many = folder(2, 2);
        write(&many, 0, "NEEDLE\n");
        write(&many, 1, "needle\n");
        write(&many, 2, "needle NEEDLE\n");
        write(&many, 3, "needle\n");
        many.fill_claims(1);
        let tabs = many.worker.tabs.len();
        many.replace_folder_with(TEXT, |_| ());
        assert_eq!(many.worker.search.status.message, too_many(2, 1));
        assert_eq!(many.worker.tabs.len(), tabs);
        // With another text each of them changes, also when that was not the one
        // of the count.
        many.replace_folder_with("thread", |_| ());
        assert_eq!(many.worker.search.status.message, too_many(4, 1));
        many.search_folder(Operation::List, Some(1), TEXT);
        many.search_folder(Operation::ReplaceAll, None, "thread");
        assert_eq!(many.worker.search.status.message, too_many(4, 1));
    }
}

/// What the search found stays known when its rows are dropped, and over a
/// Replace All that was canceled.
#[test]
fn a_changed_file_is_named_after_a_look_or_a_cancel() {
    let mut many = Many::new(300, 12);
    many.until("they did not sleep", |worker| worker.awake.len() <= 12);
    many.search(Operation::First);
    let count = many.worker.search.status.rows.count;
    let path = many.root.path().join("files/0207.txt");
    fs::write(path, format!("{TEXT} {TEXT} {TEXT}\n")).unwrap();
    let generation = many.worker.search.status.rows.generation;
    let last = PageRequest {
        generation,
        start: count - 1,
        jump: None,
        navigation: None,
    };
    many.worker.action(Action::SearchPage(last)).unwrap();
    many.until("its rows are still listed", |worker| {
        worker.search.status.rows.count == count - 2
    });
    for cancel in ["before", "after"] {
        many.start(Operation::ReplaceAll);
        many.until("nothing was replaced", |worker| {
            cancel == "before" || worker.search.status.changed >= 2
        });
        many.worker.action(Action::CancelSearch).unwrap();
        many.settle();
        assert_eq!(many.worker.search.status.notices, [""; 0], "{cancel}");
    }
    many.search(Operation::ReplaceAll);
    assert_eq!(
        many.worker.search.status.notices,
        ["0207.txt changed since the search: replaced 3 of 2 matches"]
    );
}

/// The rows of a tab that is not loaded go when its file has another text,
/// whether they are drawn from the file or the tab is loaded.
#[test]
fn rows_of_a_file_that_changed_are_dropped() {
    for load in [false, true] {
        let mut many = Many::new(300, 12);
        many.until("they did not sleep", |worker| worker.awake.len() <= 12);
        many.search(Operation::First);
        let (count, late) = (many.worker.search.status.rows.count, 207);
        assert_eq!(many.outcomes()[late], (2, "Complete"));
        let path = many.root.path().join(format!("files/{late:04}.txt"));
        fs::write(path, format!("line {late}\nno such text in it now\n")).unwrap();
        if load {
            many.worker.switch_tab(many.tabs[late]).unwrap();
        } else {
            let generation = many.worker.search.status.rows.generation;
            let last = PageRequest {
                generation,
                start: count - 1,
                jump: None,
                navigation: None,
            };
            many.worker.action(Action::SearchPage(last)).unwrap();
        }
        many.until("its rows are still listed", |worker| {
            worker.search.status.rows.count == count - 2
        });
        assert_eq!(many.outcomes()[late], (0, "Stale; search again"));
        let label = many.worker.label_of(many.tabs[late]).to_string();
        let rows = many.rows();
        assert!(rows.iter().all(|row| row.0 != label), "load: {load}");
        assert!(rows.iter().all(|row| row.3.contains("[needle]")));
    }
}

/// Scratches sleep only when their text is stored. A Replace All does not wait
/// for the time when that is due.
#[test]
fn replace_all_goes_through_many_scratches() {
    let root = tempfile::tempdir().unwrap();
    let (mut worker, events) = window(root.path(), 12);
    let count = 60;
    let tabs = (0..count).map(|n| {
        worker.action(Action::New).unwrap();
        let text = format!("{TEXT} {n}\n");
        worker.action(Action::Insert(text)).unwrap();
        worker.poll_background();
        worker.tab.screen.tab.unwrap()
    });
    let tabs = tabs.collect();
    let mut many = Many {
        root,
        worker,
        events,
        tabs,
        most: 0,
    };
    many.until("they did not sleep", |worker| worker.awake.len() <= 12);
    let hour = Duration::from_secs(3_600);
    many.worker.set_shared_interval(hour);
    many.start(Operation::ReplaceAll);
    let mut awake = 0;
    while many.worker.search.busy() {
        many.poll();
        awake = awake.max(many.worker.awake.len());
    }
    assert_eq!(many.worker.search.status.changed, count);
    assert!(awake <= 16, "{awake} tabs were awake");
    assert!((0..count).all(|n| many.contents(n) == format!("thread {n}\n")));
}

impl Many {
    pub(super) fn file(&self, n: usize) -> PathBuf {
        self.root.path().join(format!("files/{n:04}.txt"))
    }

    /// Show tab `n`, and run the editor until its text is there, or why not.
    fn show(&mut self, n: usize) {
        let tab = self.tabs[n];
        // One that cannot be opened says so.
        let _ = self.worker.switch_tab(tab);
        self.until("it was not loaded", |worker| !worker.loads_file(tab));
    }

    /// Have what is in tab `n` saved.
    fn save(&mut self, n: usize) {
        self.show(n);
        self.worker.action(Action::Save(None)).unwrap();
        let tab = self.tabs[n];
        self.until("it was not saved", |worker| {
            let info = worker.state(tab).unwrap().info.as_ref();
            !info.unwrap().dirty && worker.saves.is_empty()
        });
    }
}

/// A match that the user was not told of stays until they have searched again,
/// however often they press Replace All before that, and whatever became of it.
#[test]
fn replace_all_leaves_out_what_was_not_read_until_the_next_find() {
    for case in ["nothing to replace", "no room", "canceled"] {
        let mut many = folder(40, 0);
        fs::write(many.file(1), format!("{TEXT}\0")).unwrap();
        for n in 0..40 {
            let has_match = match case {
                "nothing to replace" => false,
                "no room" => n < 5,
                _ => true,
            };
            if n != 1 && !has_match {
                fs::write(many.file(n), "nothing\n").unwrap();
            }
        }
        if case == "no room" {
            many.show(39);
            let insert = Action::Insert("more ".into());
            many.worker.action(insert).unwrap();
            many.fill_claims(3);
        }
        many.search(Operation::First);
        assert!(many.outcomes()[1].1.starts_with("Skipped: "), "{case}");
        fs::write(many.file(1), format!("{TEXT} at last\n")).unwrap();

        if case == "canceled" {
            many.start(Operation::ReplaceAll);
            many.until("nothing was replaced", |worker| {
                worker.search.status.changed >= 1
            });
            many.worker.action(Action::CancelSearch).unwrap();
            many.settle();
            assert!(many.worker.search.status.message.starts_with("Cancelled"));
        } else {
            many.search(Operation::ReplaceAll);
            assert_eq!(many.worker.search.status.changed, 0, "{case}");
        }
        assert!(!many.modified(1), "{case}");
        if case == "no room" {
            assert_eq!(many.worker.search.status.message, too_many(4, 3));
            many.save(39);
        }
        many.search(Operation::ReplaceAll);
        // The list, and with it what is said of each tab, is a new one only when
        // something was replaced.
        let said = many.replaced(1).unwrap_or_else(|| many.outcomes()[1]);
        assert_eq!(said, LEFT_OUT, "{case}");
        assert_eq!(many.worker.search.status.rows.error, None, "{case}");
        assert!(!many.modified(1), "{case}: nobody was told of this match");
        let others = [0, 2, 3, 4].map(|n| many.modified(n));
        assert_eq!(others, [case != "nothing to replace"; 4], "{case}");

        if case == "no room" {
            many.save(0);
        }
        many.search(Operation::First);
        assert_eq!(many.outcomes()[1], (1, "Complete"), "{case}");
        many.search(Operation::ReplaceAll);
        assert!(many.modified(1), "{case}");
        assert_eq!(many.contents(1), "thread at last\n");
    }
}

/// A Next that the user cancels tells them of no match that it has not come to. One that
/// ends has counted them all.
#[test]
fn a_canceled_next_leaves_what_was_not_read() {
    for is_canceled in [true, false] {
        let mut many = folder(40, 0);
        fs::write(many.file(39), format!("{TEXT}\0")).unwrap();
        many.search(Operation::First);
        assert!(many.outcomes()[39].1.starts_with("Skipped: "));
        fs::write(many.file(39), format!("{TEXT} at last\n")).unwrap();
        if is_canceled {
            many.start(Operation::Next);
            many.worker.action(Action::CancelSearch).unwrap();
            many.settle();
            assert_eq!(many.outcomes()[39], (0, "Unprocessed"));
        } else {
            many.search(Operation::Next);
            assert_eq!(many.outcomes()[39], (1, "Complete"));
        }
        many.search(Operation::ReplaceAll);
        let replaced = (1, "Replaced; 0 history entries pruned");
        let said = if is_canceled { LEFT_OUT } else { replaced };
        assert_eq!(many.replaced(39), Some(said));
        assert_eq!(many.modified(39), !is_canceled);
        assert!(many.modified(0));
    }
}

/// The same for a tab that was open already, and whose file could not be read
/// then. Where the matches are counted before, it is not replaced either: the
/// numbers that the user confirmed are of the other tabs.
#[test]
fn replace_all_leaves_a_tab_that_opens_after_the_search() {
    for is_counted in [false, true] {
        let mut many = folder(2, 1);
        fs::write(many.file(1), format!("{TEXT}\0")).unwrap();
        let tab = many.tabs[1];
        many.show(1);
        assert!(many.worker.state(tab).unwrap().open_failed);
        many.show(0);
        if is_counted {
            many.search_folder(Operation::List, Some(1), "thread");
        } else {
            many.search(Operation::First);
        }
        fs::write(many.file(1), format!("{TEXT} at last\n")).unwrap();
        // What the tab's Retry does.
        many.worker.action(Action::RetryRefresh(tab)).unwrap();
        many.show(1);
        assert!(!many.worker.state(tab).unwrap().open_failed);

        if is_counted {
            many.search_folder(Operation::ReplaceAll, None, "thread");
            assert_eq!(many.worker.search.status.message, super::CHANGED);
            assert!(!many.modified(0));
        } else {
            many.search(Operation::ReplaceAll);
            assert_eq!(many.replaced(1), Some(LEFT_OUT));
            assert!(many.modified(0));
        }
        assert!(!many.modified(1), "counted: {is_counted}");
    }
}

/// A tab that the search could not read is looked at where it is, also when it
/// is awake by then. Without a match there is nothing to skip. One that is being
/// edited cannot be looked at, so it stays as it is.
#[test]
fn replace_all_looks_at_a_tab_that_was_not_read() {
    for is_edited in [false, true] {
        let mut many = folder(2, 0);
        fs::write(many.file(1), format!("{TEXT}\0")).unwrap();
        many.search(Operation::First);
        fs::write(many.file(1), "nothing\n").unwrap();
        many.show(1);
        // Actions for the tab that is shown would settle the edit.
        many.show(0);
        let state = many.worker.state_mut(many.tabs[1]).unwrap();
        assert!(state.is_searchable());
        state.pending_edit = is_edited.then(|| CommittedEdit {
            known: false,
            before: Position::default().into(),
            endpoints: vec![0],
            primary: 0,
            history_pruned: 0,
        });
        many.search(Operation::ReplaceAll);
        let said = if is_edited {
            LEFT_OUT
        } else {
            (0, super::UNCHANGED)
        };
        assert_eq!(many.replaced(1), Some(said));
        assert!(many.modified(0) && !many.modified(1));
    }
}

/// A session of a folder, and another window with a session of its own that shows
/// a file, which it can move over.
struct Two {
    many: Many,
    peer: Coordinator,
    _events: Receiver<Event>,
    home: Id,
    away: Id,
}

impl Two {
    fn new(many: Many, shown: &str) -> Self {
        let (mut peer, events) = window(many.root.path(), 12);
        peer.action(Action::NewSession("Other".into())).unwrap();
        let path = many.root.path().join(shown);
        peer.open_and_switch(&path).unwrap();
        let home = many.worker.session_scope().unwrap();
        let away = peer.session_scope().unwrap();
        assert_ne!(away, home);
        Self {
            many,
            peer,
            _events: events,
            home,
            away,
        }
    }

    /// The other window moves its tab here.
    fn moves_over(&mut self) {
        let profile = self.peer.shared.as_ref().unwrap().profile();
        let sessions = profile.call(|registry| registry.page(None)).unwrap();
        let of = |id| {
            let session = sessions.iter().find(|session| session.id == id).unwrap();
            (session.id, session.membership)
        };
        let request = MoveRequest {
            source: of(self.away),
            destination: of(self.home),
            tabs: vec![self.peer.tab.screen.tab.unwrap()],
            group: None,
            gate: Arc::default(),
        };
        self.peer.action(Action::MoveTabs(request)).unwrap();
    }

    /// It moves file number `n` here, and that is tab `n` by then.
    fn brings_over(mut self, n: usize) -> Many {
        self.moves_over();
        let mut many = self.many;
        let file = many.file(n);
        many.until("it did not come", |worker| {
            worker.session_files().contains_key(file.as_os_str())
        });
        assert_eq!(many.tabs.len(), n);
        many.tabs
            .push(many.worker.session_files()[file.as_os_str()]);
        many
    }
}

/// The user confirms a number of matches, and those in a tab that comes after
/// the count are not among them, whether this window opened it or another moved
/// it here. Then nothing is replaced, and the next count has them.
#[test]
fn a_tab_that_comes_after_the_count_is_not_replaced() {
    for is_moved in [false, true] {
        let many = folder(2, 1);
        let other = many.root.path().join("outside.txt");
        fs::write(&other, format!("{TEXT} {TEXT}\n")).unwrap();
        let mut two = Two::new(many, "outside.txt");
        two.many.search_folder(Operation::List, Some(1), "thread");
        let (_, counts) = two.many.worker.search.status.counted.unwrap();
        assert!(counts.complete);
        assert_eq!((counts.tab_matches, counts.file_matches), (2, 1));
        let tabs = two.many.worker.tabs.len();
        if is_moved {
            two.moves_over();
        } else {
            two.many.worker.add_files(vec![other.clone()]);
        }
        let mut many = two.many;
        many.until("it did not come", |worker| {
            worker.session_files().contains_key(other.as_os_str())
        });
        many.tabs
            .push(many.worker.session_files()[other.as_os_str()]);

        many.search_folder(Operation::ReplaceAll, None, "thread");
        let status = &many.worker.search.status;
        assert_eq!(status.message, super::CHANGED, "moved: {is_moved}");
        assert_eq!(status.rows.error.as_deref(), Some(super::CHANGED));
        assert_eq!(many.worker.tabs.len(), tabs + 1, "no file was opened");
        assert!((0..3).all(|n| !many.modified(n)), "moved: {is_moved}");

        many.replace_folder_with("thread", |many| {
            let (_, counts) = many.worker.search.status.counted.unwrap();
            assert_eq!((counts.tab_matches, counts.file_matches), (4, 1));
        });
        assert_eq!(many.worker.search.status.processed, 5);
        assert_eq!(many.contents(2), "thread thread\n");
    }
}

/// A file that was counted as one that is not open can be in a tab by then. Its
/// matches are replaced there, and the user is told when they are not as many.
#[test]
fn a_counted_file_that_comes_in_a_tab_is_replaced_there() {
    for (is_changed, closed) in [(false, 1), (true, 1), (false, 2), (true, 2)] {
        let mut two = Two::new(folder(1, closed), "files/0001.txt");
        two.many.search_folder(Operation::List, Some(1), "thread");
        let (_, counts) = two.many.worker.search.status.counted.unwrap();
        assert_eq!((counts.tabs, counts.files), (1, closed as u64));
        two.moves_over();
        let mut many = two.many;
        let file = many.file(1);
        if is_changed {
            fs::write(&file, format!("{TEXT} {TEXT} 1\n")).unwrap();
        }
        many.until("it did not come", |worker| {
            worker.session_files().contains_key(file.as_os_str())
        });
        many.tabs
            .push(many.worker.session_files()[file.as_os_str()]);

        many.search_folder(Operation::ReplaceAll, None, "thread");
        let status = &many.worker.search.status;
        assert_eq!(status.rows.error, None);
        let replaced = 1 + u64::from(is_changed);
        assert_eq!(status.processed, closed as u64 + replaced);
        let said = "0001.txt changed since the search: replaced 2 of 1 match";
        assert_eq!(status.notices, vec![said; usize::from(is_changed)]);
        let text = format!("{}1\n", "thread ".repeat(replaced as usize));
        assert_eq!(many.contents(1), text);
    }
}

/// A tab whose file is read again after the count, because another program has
/// changed it, is replaced, and the user is told that the number was another one.
#[test]
fn an_open_tab_that_changed_after_the_count_is_named() {
    let needles = |count| format!("{}\n", [TEXT].repeat(count).join(" "));
    for (before, after) in [(1, 3), (1, 0), (0, 2)] {
        let mut many = folder(3, 1);
        fs::write(many.file(1), needles(before)).unwrap();
        let permit = many.worker.service.reserve_interaction(256 << 10);
        let monitor = crate::editor::refresh::Monitor::new(permit.unwrap(), false);
        many.worker.monitor = Some(monitor.unwrap());
        for n in 0..3 {
            many.show(n);
        }
        let (file, tab) = (many.file(1), many.tabs[1]);
        many.replace_folder_with("thread", |many| {
            let revision = |worker: &Coordinator| {
                let info = worker.state(tab).unwrap().info.as_ref();
                info.unwrap().revision
            };
            let counted = revision(&many.worker);
            fs::write(&file, needles(after)).unwrap();
            many.until("it was not read again", |worker| {
                revision(worker) != counted
            });
        });
        let status = &many.worker.search.status;
        assert_eq!(status.rows.error, None);
        assert_eq!(status.processed, 3 + after as u64);
        let matches = super::plural(before as u64, "match", "matches");
        let said = format!("replaced {after} of {before} {matches}");
        let said = format!("0001.txt changed since the search: {said}");
        assert_eq!(status.notices, [said]);
        assert_eq!(many.modified(1), after != 0);
    }
}

/// The same when its tab is one of those that the window names for the replacement. The
/// new text has the old one in it, so that a second replacement would show.
#[test]
fn a_counted_file_that_came_is_replaced_once() {
    const TWICE: &str = "needle needle";
    for (is_named, closed) in [(true, 1), (false, 1), (true, 3), (false, 3)] {
        let case = format!("named: {is_named}, {closed} files");
        let mut two = Two::new(folder(1, closed), "files/0001.txt");
        two.many.search_folder(Operation::List, Some(1), TWICE);
        let mut many = two.brings_over(1);
        let came = many.tabs[1];
        let tabs = many.worker.tabs.iter().map(|tab| tab.id);
        let tabs = tabs.filter(|tab| is_named || *tab != came);
        let scope = ReplacementScope {
            current: many.worker.tab.screen.tab,
            tabs: tabs.map(|tab| (tab, false)).collect(),
        };
        many.replace_folder_in(Some(scope), TWICE);
        let status = &many.worker.search.status;
        assert_eq!(status.rows.error, None, "{case}");
        assert_eq!(status.changed, 1 + closed, "{case}");
        assert_eq!(status.processed, 1 + closed as u64, "{case}");
        assert_eq!(many.contents(1), format!("{TWICE} 1\n"), "{case}");
    }
}

/// Another program moves one counted file over another, and a tab of that path comes. Both
/// were in the same place then, and it is replaced once. The user is told of the file that
/// is not there any more.
#[test]
fn a_counted_file_that_was_moved_over_another_is_replaced_once() {
    const TWICE: &str = "needle needle";
    for scope in [None, Some(true), Some(false)] {
        let mut many = folder(1, 2);
        many.search_folder(Operation::List, Some(1), TWICE);
        let (from, to) = (many.file(2), many.file(1));
        fs::rename(from, &to).unwrap();
        many.worker.add_files(vec![to.clone()]);
        let came = many.worker.session_files()[to.as_os_str()];
        many.tabs.push(came);
        // Whether the window knows this tab as the user confirms the replacement.
        let scope = scope.map(|is_named| {
            let tabs = many.worker.tabs.iter().map(|tab| tab.id);
            let tabs = tabs.filter(|tab| is_named || *tab != came);
            ReplacementScope {
                current: many.worker.tab.screen.tab,
                tabs: tabs.map(|tab| (tab, false)).collect(),
            }
        });
        many.replace_folder_in(scope.clone(), TWICE);
        let case = format!("{scope:?}");
        let status = &many.worker.search.status;
        assert_eq!(status.rows.error, None, "{case}");
        assert_eq!((status.processed, status.changed), (2, 2), "{case}");
        let said = ["0002.txt was not changed: it could not be opened"];
        assert_eq!(status.notices, said, "{case}");
        assert_eq!(many.contents(1), format!("{TWICE} 2\n"), "{case}");
    }
}

/// A Replace All that was given up before it began says nothing of its files later.
#[test]
fn a_replace_all_that_never_began_says_nothing_later() {
    let mut many = folder(2, 1);
    many.search_folder(Operation::List, Some(1), "thread");
    // It waits until the matches on the screen are highlighted.
    for operation in [Operation::Decorate, Operation::ReplaceAll] {
        let request = many.folder_request(operation, None, "thread");
        many.worker.action(Action::Search(request)).unwrap();
    }
    assert!(many.worker.search.pending.is_some());
    many.worker.action(Action::CancelSearch).unwrap();
    many.settle();
    assert!((0..2).all(|n| !many.modified(n)));
    let shown = SearchRequest {
        all: false,
        ..request(Operation::ReplaceAll)
    };
    many.worker.action(Action::Search(shown)).unwrap();
    many.settle();
    let status = &many.worker.search.status;
    assert_eq!((status.changed, &status.notices), (1, &Vec::new()));
}

/// Only so many tabs can have unsaved changes. The one that came is among them, unless it
/// has some already. When they are too many, no file is opened either.
#[test]
fn no_file_is_opened_when_there_is_no_room() {
    for (room, is_edited, is_enough) in [(3, false, false), (4, false, true), (3, true, true)] {
        let case = format!("{room} more, edited: {is_edited}");
        let mut many = folder(1, 3);
        many.search_folder(Operation::List, Some(1), "thread");
        let file = many.file(1);
        many.worker.add_files(vec![file.clone()]);
        many.tabs
            .push(many.worker.session_files()[file.as_os_str()]);
        if is_edited {
            many.show(1);
            many.worker.action(Action::Insert("more ".into())).unwrap();
            many.show(0);
        }
        let tabs = many.worker.tabs.len();
        many.fill_claims(room);
        many.search_folder(Operation::ReplaceAll, None, "thread");
        // The open tab, the one that came, and two files.
        let status = &many.worker.search.status;
        assert_eq!(status.changed, if is_enough { 4 } else { 0 }, "{case}");
        if !is_enough {
            assert_eq!(status.message, too_many(4, 3));
        }
        let opened = if is_enough { 2 } else { 0 };
        assert_eq!(many.worker.tabs.len(), tabs + opened, "{case}");
        let modified = [0, 1].map(|n| many.modified(n));
        assert_eq!(modified, [is_enough, is_enough || is_edited], "{case}");
    }
}

/// A tab that came after the count and that nobody can change holds nothing up. When its
/// file was counted, the user is told why it was not changed.
#[test]
fn a_tab_that_came_and_can_not_be_changed_is_named() {
    enum Came {
        /// Its file is no text any more. First nobody has opened it, then a tab has tried.
        NotAtAll,
        Broken,
        Followed,
    }
    let unopened = "0002.txt was not changed: it could not be opened";
    let followed = "0002.txt was not changed: read-only retained history";
    for (came, is_counted, said) in [
        (Came::NotAtAll, true, unopened),
        (Came::Broken, true, unopened),
        (Came::Broken, false, ""),
        (Came::Followed, true, followed),
        (Came::Followed, false, ""),
    ] {
        let mut many = folder(2, 2);
        let outside = many.root.path().join("outside.txt");
        fs::write(&outside, format!("{TEXT}\n")).unwrap();
        let file = if is_counted { many.file(2) } else { outside };
        many.replace_folder_with("thread", |many| match came {
            Came::NotAtAll => fs::write(&file, format!("{TEXT}\0")).unwrap(),
            Came::Broken => {
                fs::write(&file, format!("{TEXT}\0")).unwrap();
                many.worker.add_files(vec![file.clone()]);
                many.tabs
                    .push(many.worker.session_files()[file.as_os_str()]);
                many.show(2);
                assert!(many.worker.state(many.tabs[2]).unwrap().open_failed);
                many.show(0);
            }
            Came::Followed => {
                let source = crate::stream::Source::Follow(file.clone());
                many.worker.add_stream(source, false).unwrap();
            }
        });
        let status = &many.worker.search.status;
        assert_eq!(status.rows.error, None);
        let said: Vec<&str> = [said].into_iter().filter(|said| !said.is_empty()).collect();
        assert_eq!(status.notices, said);
        assert_eq!(status.changed, if is_counted { 3 } else { 4 });
    }
}
