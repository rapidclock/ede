//! Find and Replace All in a session with thousands of tabs.

use super::{
    results::{PAGE_SIZE, Row},
    *,
};
use crate::editor::{
    session::Rest,
    shared::Shared,
    tests::{contents, coordinator},
};
use std::{
    fs,
    sync::mpsc::{Receiver, sync_channel},
};

/// These tabs have unsaved changes and are asleep.
const CHANGED: Range<usize> = 100..150;

/// These have been visited after them.
const VISITED: Range<usize> = 160..172;

/// What the search looks for.
const TEXT: &str = "needle";

/// Files of a session, and a window that has them all open.
struct Many {
    root: tempfile::TempDir,
    worker: Coordinator,
    events: Receiver<Event>,
    /// The tabs with files, in their order.
    tabs: Vec<TabId>,
    /// The most files that were open at a time ([`Self::poll`]).
    most: usize,
}

/// A window on a profile of its own in `root`, that keeps its working files
/// there too, with at most `awake` tabs awake.
fn window(root: &Path, awake: usize) -> (Coordinator, Receiver<Event>) {
    let mut options = OpenOptions {
        working_directory: Some(root.join("work")),
        ..OpenOptions::default()
    };
    options.limits.awake_tabs = awake;
    fs::create_dir_all(root.join("work")).unwrap();
    let mut window = coordinator(options);
    let (events, seen) = sync_channel(4_096);
    window.events = events;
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
    /// A session with `count` files, of which `awake` can be awake.
    fn new(count: usize, awake: usize) -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("files")).unwrap();
        let paths = write_files(&root.path().join("files"), count);
        let (mut worker, events) = window(root.path(), awake);
        worker.add_files(paths.clone());
        let open = worker.session_files();
        let tabs: Vec<_> = paths.iter().map(|path| open[path.as_path()]).collect();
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

    fn poll(&mut self) {
        self.worker.poll_background();
        self.most = self.most.max(self.open_files());
    }

    /// Run the editor until `done` holds.
    fn until(&mut self, what: &str, done: impl Fn(&Coordinator) -> bool) {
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
    fn working_folders(&self) -> usize {
        fn below(folder: &Path) -> usize {
            let entries = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap());
            let folders = entries.filter(|entry| entry.file_type().unwrap().is_dir());
            folders.map(|entry| 1 + below(&entry.path())).sum()
        }
        below(&self.root.path().join("work"))
    }

    fn rest(&self, n: usize) -> Rest {
        self.worker.state(self.tabs[n]).unwrap().rest
    }

    fn count(&self, rest: Rest) -> usize {
        (0..self.tabs.len())
            .filter(|n| self.rest(*n) == rest)
            .count()
    }

    fn search(&mut self, operation: Operation) {
        self.start(operation);
        self.settle();
    }

    fn start(&mut self, operation: Operation) {
        let request = request(operation);
        self.worker.action(Action::Search(request)).unwrap();
    }

    fn settle(&mut self) {
        self.until("the search did not end", |worker| {
            !worker.search.busy() && !worker.search.scanning()
        });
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
    fn rows(&mut self) -> Vec<(String, u64, u64, String)> {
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
    fn outcomes(&self) -> Vec<(u64, &str)> {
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

    fn failures(&self) -> Vec<Event> {
        let events = self.events.try_iter();
        events
            .filter(|event| matches!(event, Event::Failure(_) | Event::OpenFailed(_)))
            .collect()
    }
}

fn request(operation: Operation) -> SearchRequest {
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
    many.search(Operation::First);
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
