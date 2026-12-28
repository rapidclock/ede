//! Lists the folders of a server for the folder panel.
//!
//! Every question to a server takes a while, so several workers share the
//! requests, and each asks for many things at once: about all folders that wait
//! at the moment, and about all links in them. What a connection cut off gets
//! no answer (see [`Lister`](super::tree::Lister)).
//!
//! The server says what everything is and where a link leads to. ede follows no
//! link by itself, so a chain can be as long as the server allows.

use super::tree::{Check, Contents, Entry, Identity, Kind, Link, NOT_FOUND, Reply, Request, Stamp};
use crate::{
    picker::place::{ENTRIES, NAME_BYTES},
    ssh::files::{self, Attributes, Files},
};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
};

/// One that lists a large folder does not hold up the others.
const WORKERS: usize = 4;
/// How many requests one of them takes at a time.
const TOGETHER: usize = 32;

struct Job {
    id: u64,
    files: Files,
    request: Request,
}

/// The threads that list the folders of one panel. They end with this.
pub(super) struct Workers {
    requests: Sender<Job>,
    stop: Arc<AtomicBool>,
}

struct Worker {
    /// The opened folder.
    root: PathBuf,
    requests: Arc<Mutex<Receiver<Job>>>,
    replies: Sender<Reply>,
    stop: Arc<AtomicBool>,
}

/// A folder to list.
struct Wanted {
    id: u64,
    /// Relative to the opened folder.
    folder: PathBuf,
    /// The stamp of its listing before.
    before: Option<Stamp>,
}

/// What was read of a folder so far.
#[derive(Default)]
struct Read {
    entries: Vec<Entry>,
    /// The entries that the server did not say enough about.
    unknown: Vec<usize>,
    links: Vec<usize>,
    /// How many bytes the names have.
    bytes: usize,
    stamp: Option<Stamp>,
    is_cut: bool,
}

impl Workers {
    pub(super) fn start(root: PathBuf) -> (Self, Receiver<Reply>) {
        let (requests, inbox) = mpsc::channel();
        let (outbox, replies) = mpsc::channel();
        let inbox = Arc::new(Mutex::new(inbox));
        let stop = Arc::<AtomicBool>::default();
        for _ in 0..WORKERS {
            let worker = Worker {
                root: root.clone(),
                requests: inbox.clone(),
                replies: outbox.clone(),
                stop: stop.clone(),
            };
            // Without any of them, nobody takes a request.
            let _ = thread::Builder::new()
                .name("ede-server-list".into())
                .spawn(move || while worker.work().is_some() {});
        }
        (Self { requests, stop }, replies)
    }

    pub(super) fn send(&self, id: u64, files: &Files, request: Request) -> Result<(), Request> {
        let files = files.clone();
        let sent = self.requests.send(Job { id, files, request });
        sent.map_err(|error| error.0.request)
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn kind(attributes: &Attributes) -> Kind {
    if attributes.is_folder() {
        Kind::Folder
    } else if attributes.is_file() {
        Kind::File
    } else {
        Kind::Special
    }
}

/// When it was changed last, in seconds.
fn modified(attributes: &Attributes) -> Option<u32> {
    attributes.times.map(|(_, modified)| modified)
}

fn reason(error: &files::Error) -> String {
    match error {
        files::Error::NoSuchFile => NOT_FOUND.into(),
        error => error.to_string(),
    }
}

impl Read {
    /// Take one more entry. False when these are enough.
    fn take(&mut self, name: files::Name) -> bool {
        self.bytes += name.name.len();
        self.is_cut = self.entries.len() == ENTRIES || self.bytes > NAME_BYTES;
        if self.is_cut {
            return false;
        }
        let place = self.entries.len();
        if name.attributes.mode.is_none() {
            self.unknown.push(place);
        } else if name.attributes.is_link() {
            self.links.push(place);
        }
        self.entries.push(Entry {
            name: name.name,
            kind: kind(&name.attributes),
            link: None,
        });
        true
    }

    fn contents(self) -> Contents {
        let mut entries = self.entries;
        super::tree::sort(&mut entries);
        Contents {
            entries,
            stamp: self.stamp,
            is_cut: self.is_cut,
        }
    }
}

impl Worker {
    /// Take some requests and carry them out. `None` when there will be none
    /// any more.
    fn work(&self) -> Option<()> {
        let mut jobs = Vec::new();
        {
            let requests = self.requests.lock().ok()?;
            jobs.push(requests.recv().ok()?);
            while jobs.len() < TOGETHER
                && let Ok(job) = requests.try_recv()
            {
                jobs.push(job);
            }
        }
        if self.stop.load(Ordering::Relaxed) {
            return None;
        }
        // What was asked over a connection before this one is asked again.
        let files = jobs.last()?.files.clone();
        let jobs = jobs.into_iter().filter(|job| job.files.is_same(&files));
        let mut wanted = Vec::new();
        for Job { id, request, .. } in jobs {
            match request {
                Request::List(folder) => wanted.push(Wanted {
                    id,
                    folder,
                    before: None,
                }),
                Request::Check(checks) => {
                    // Nothing more comes when the connection has ended.
                    let _ = self.list(&files, std::mem::take(&mut wanted));
                    let _ = self.check(&files, id, checks);
                    self.replies.send(Reply::Checked).ok()?;
                }
                #[cfg(test)]
                Request::Pause(barrier) => {
                    let _ = self.list(&files, std::mem::take(&mut wanted));
                    barrier.wait();
                }
            }
        }
        let _ = self.list(&files, wanted);
        Some(())
    }

    fn stop(&self) -> impl Fn() -> bool {
        || self.stop.load(Ordering::Relaxed)
    }

    /// The full path of a folder in the opened one.
    fn path(&self, folder: &Path) -> PathBuf {
        if folder.as_os_str().is_empty() {
            return self.root.clone();
        }
        self.root.join(folder)
    }

    fn send(&self, wanted: &Wanted, listed: Result<Contents, String>) {
        let folder = wanted.folder.clone();
        // The panel can be gone.
        let _ = self.replies.send(Reply::Listed(wanted.id, folder, listed));
    }

    /// List folders and send each as soon as all of it is known.
    fn list(&self, files: &Files, mut wanted: Vec<Wanted>) -> Result<(), files::Error> {
        let stop = &self.stop();
        // The times come first, so that the next check notices what changes
        // from now on.
        let paths: Vec<_> = wanted.iter().map(|it| self.path(&it.folder)).collect();
        let mut stamps: Vec<_> = paths.iter().map(|_| None).collect();
        let mut found = |at: usize, found| stamps[at] = Some(found);
        files.look_through_all(&paths, &mut found, stop)?;
        let mut real: Vec<_> = paths.iter().map(|_| None).collect();
        files.resolve_all(&paths, &mut |at: usize, found| real[at] = Some(found), stop)?;
        let stamps = stamps.into_iter().zip(real).map(|both| match both {
            (Some(Ok(found)), Some(Ok(_))) if !found.is_folder() => Err("Not a folder".into()),
            (Some(Ok(found)), Some(Ok(real))) => Ok((real, modified(&found))),
            (Some(Err(error)), _) | (_, Some(Err(error))) => Err(reason(&error)),
            _ => Err("No answer".into()),
        });
        let mut reads = Vec::new();
        for (stamp, wanted) in stamps.zip(std::mem::take(&mut wanted)) {
            match stamp {
                Ok((real, modified)) => {
                    let stamp = Stamp::of_server(real, modified, wanted.before.as_ref());
                    let read = Read {
                        stamp: Some(stamp),
                        ..Read::default()
                    };
                    reads.push((wanted, read));
                }
                Err(reason) => self.send(&wanted, Err(reason)),
            }
        }

        let paths: Vec<_> = reads.iter().map(|(it, _)| self.path(&it.folder)).collect();
        let reads = RefCell::new(reads);
        let mut unfinished = Vec::new();
        files.list_all(
            &paths,
            &mut |at, name| reads.borrow_mut()[at].1.take(name),
            &mut |at, listed| {
                let (wanted, read) = &mut reads.borrow_mut()[at];
                match listed {
                    Err(error) => self.send(wanted, Err(reason(&error))),
                    Ok(()) if read.unknown.is_empty() && read.links.is_empty() => {
                        self.send(wanted, Ok(std::mem::take(read).contents()));
                    }
                    Ok(()) => unfinished.push(at),
                }
            },
            stop,
        )?;
        let mut reads = reads.into_inner();

        // What the listings did not say of some entries.
        let mut entries = Vec::new();
        for at in &unfinished {
            let unknown = std::mem::take(&mut reads[*at].1.unknown);
            entries.extend(unknown.into_iter().map(|entry| (*at, entry)));
        }
        let path = |reads: &[(Wanted, Read)], (at, entry): (usize, usize)| {
            paths[at].join(&reads[at].1.entries[entry].name)
        };
        let asked: Vec<_> = entries.iter().map(|it| path(&reads, *it)).collect();
        let mut found = |place: usize, found: Result<Attributes, _>| {
            let (at, entry) = entries[place];
            let read = &mut reads[at].1;
            // One that has gone meanwhile stays an entry that does not open.
            if let Ok(found) = found {
                read.entries[entry].kind = kind(&found);
                if found.is_link() {
                    read.links.push(entry);
                }
            }
        };
        files.look_all(&asked, &mut found, stop)?;

        let mut links = Vec::new();
        for at in &unfinished {
            links.extend(reads[*at].1.links.iter().map(|entry| (*at, *entry)));
        }
        let asked: Vec<_> = links.iter().map(|it| path(&reads, *it)).collect();
        let followed = self.follow(files, &asked)?;
        for ((at, entry), (kind, link)) in links.into_iter().zip(followed) {
            let entry = &mut reads[at].1.entries[entry];
            (entry.kind, entry.link) = (kind, Some(link));
        }
        for at in unfinished {
            let (wanted, read) = &mut reads[at];
            self.send(wanted, Ok(std::mem::take(read).contents()));
        }
        Ok(())
    }

    /// What each of these links leads to.
    fn follow(&self, files: &Files, links: &[PathBuf]) -> Result<Vec<(Kind, Link)>, files::Error> {
        let stop = &self.stop();
        let unreadable = |error: &files::Error| Link::Unreadable(error.to_string());
        let mut all: Vec<_> = links
            .iter()
            .map(|_| (Kind::Special, Link::Resolved(None)))
            .collect();
        let mut found = |at: usize, found: Result<Attributes, _>| match found {
            Ok(found) => all[at].0 = kind(&found),
            Err(error) => all[at].1 = unreadable(&error),
        };
        files.look_through_all(links, &mut found, stop)?;
        let mut there: Vec<usize> = (0..links.len()).collect();
        there.retain(|at| all[*at].1 == Link::Resolved(None));
        let paths: Vec<_> = there.iter().map(|at| links[*at].clone()).collect();
        let mut resolved = |place: usize, real: Result<PathBuf, _>| {
            all[there[place]] = match real {
                Ok(real) => {
                    let target = Identity::There(real);
                    (all[there[place]].0, Link::Resolved(Some(target)))
                }
                Err(error) => (Kind::Special, unreadable(&error)),
            }
        };
        files.resolve_all(&paths, &mut resolved, stop)?;
        Ok(all)
    }

    /// List the folders again that are not as they were.
    fn check(&self, files: &Files, id: u64, checks: Vec<Check>) -> Result<(), files::Error> {
        let stop = &self.stop();
        // One whose last listing failed is always listed again.
        let mut is_stale: Vec<_> = checks.iter().map(|check| check.stamp.is_none()).collect();
        let (mut stamped, mut paths) = (Vec::new(), Vec::new());
        for (at, check) in checks.iter().enumerate() {
            if let Some(stamp) = &check.stamp
                && let Identity::There(real) = &stamp.identity
            {
                stamped.push((at, stamp));
                paths.push(real.clone());
            }
        }
        let mut found = |place: usize, found: Result<Attributes, _>| {
            let (at, stamp) = stamped[place];
            let now = found.ok().filter(Attributes::is_folder);
            let now = now.map(|now| Stamp::of_server(paths[place].clone(), modified(&now), None));
            is_stale[at] = now.is_none_or(|now| stamp.stale(&now));
        };
        files.look_all(&paths, &mut found, stop)?;

        // A folder that is reached through links can be another one now, while
        // the one that was listed is as it was.
        let reached = |(at, stamp): &(usize, &Stamp)| {
            let shown = self.path(&checks[*at].folder);
            let is_same = |real: &PathBuf| real.as_os_str() == shown.as_os_str();
            match &stamp.identity {
                Identity::There(real) if !is_stale[*at] && !is_same(real) => Some((*at, shown)),
                _ => None,
            }
        };
        let (at, shown): (Vec<_>, Vec<_>) = stamped.iter().filter_map(reached).unzip();
        let mut found = |place: usize, real: Result<PathBuf, _>| {
            let now = real.ok().map(Identity::There);
            let before = checks[at[place]]
                .stamp
                .as_ref()
                .map(|stamp| &stamp.identity);
            is_stale[at[place]] = now.as_ref() != before;
        };
        files.resolve_all(&shown, &mut found, stop)?;

        let (mut links, mut paths) = (Vec::new(), Vec::new());
        for (at, check) in checks.iter().enumerate().filter(|(at, _)| !is_stale[*at]) {
            let folder = self.path(&check.folder);
            for (name, kind, link) in &check.links {
                paths.push(folder.join(name));
                links.push((at, kind, link));
            }
        }
        let followed = self.follow(files, &paths)?;
        for ((at, kind, link), now) in links.into_iter().zip(followed) {
            is_stale[at] |= (*kind, link) != (now.0, &now.1);
        }
        let stale = checks.into_iter().zip(is_stale).filter(|(_, it)| *it);
        let stale = stale.map(|(check, _)| Wanted {
            id,
            folder: check.folder,
            before: check.stamp,
        });
        self.list(files, stale.collect())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tree::{ENTRY_LIMIT, Lister, Mark, RowKind, Tree};
    use super::*;
    use crate::{ssh::files::tests::Remote, test_support::deadline};
    use std::{ffi::OsString, fs, os::unix::fs::symlink, time::Duration};

    /// A panel's lister and tree without the panel.
    struct Listing {
        lister: Lister,
        tree: Tree,
        /// The folders that were listed, in the order of the answers.
        listed: Vec<PathBuf>,
    }

    impl Listing {
        fn of(remote: &Remote, root: &str) -> Self {
            let root = if root.is_empty() {
                remote.home().into()
            } else {
                remote.path(root)
            };
            let mut lister = Lister::on_server(root);
            assert!(lister.connect(Some(remote.files())));
            let mut listing = Self {
                lister,
                tree: Tree::new(&[], false),
                listed: Vec::new(),
            };
            listing.ask();
            listing
        }

        /// Ask for what the tree needs, and wait for all of it.
        fn ask(&mut self) {
            let mut open = 0;
            loop {
                for folder in self.tree.wanted() {
                    self.lister.request(folder).unwrap();
                    open += 1;
                }
                if open == 0 {
                    return;
                }
                self.take();
                open -= 1;
            }
        }

        fn take(&mut self) -> bool {
            let until = deadline();
            loop {
                match self.lister.poll() {
                    Some(Reply::Listed(_, folder, listed)) => {
                        self.listed.push(folder.clone());
                        self.tree.apply_listing(folder, listed);
                        return true;
                    }
                    Some(Reply::Checked) => return false,
                    None => {
                        assert!(std::time::Instant::now() < until, "no answer");
                        thread::sleep(Duration::from_millis(1));
                    }
                }
            }
        }

        fn expand(&mut self, folder: &str) {
            assert!(self.tree.set_expanded(Path::new(folder), true), "{folder}");
            self.ask();
        }

        /// Check these folders with all their links. Which were listed again.
        fn check(&mut self, folders: &[&str]) -> Vec<PathBuf> {
            let checks = folders.iter().map(|folder| {
                let folder = PathBuf::from(folder);
                Check {
                    stamp: self.tree.stamp(&folder).cloned(),
                    links: self.tree.links(&folder, |_| true),
                    folder,
                }
            });
            assert!(self.lister.check(checks.collect()));
            self.listed.clear();
            while self.take() {}
            std::mem::take(&mut self.listed)
        }

        fn rows(&self) -> Vec<String> {
            let rows = self.tree.rows().iter().map(|row| {
                let mark = match &row.kind {
                    RowKind::Entry { mark, kind, .. } => match (mark, kind) {
                        (Mark::Plain, Kind::Folder) => "/".into(),
                        (Mark::Plain, Kind::File) => String::new(),
                        (Mark::Plain, Kind::Special) => " special".into(),
                        (Mark::Link, Kind::Folder) => "/ link".into(),
                        (Mark::Link, _) => " link".into(),
                        (Mark::Problem(problem), _) => format!(" {problem}"),
                        (Mark::Loop, _) => " loop".into(),
                    },
                    _ => String::new(),
                };
                format!("{}{}{mark}", "  ".repeat(row.depth), row.label())
            });
            rows.collect()
        }
    }

    fn make(remote: &Remote, folders: &[&str], files: &[&str]) {
        for folder in folders {
            fs::create_dir_all(remote.path(folder)).unwrap();
        }
        for file in files {
            remote.write(file, b"text\n");
        }
    }

    /// The change is so old that no other one can share its time.
    fn settle(path: &Path) {
        let day = Duration::from_secs(2 * 24 * 60 * 60);
        let folder = fs::File::open(path).unwrap();
        let time = std::time::SystemTime::now() - day;
        folder.set_modified(time).unwrap();
    }

    #[test]
    fn folders_of_a_server_are_listed_as_those_here() {
        let Some(remote) = Remote::new() else { return };
        make(
            &remote,
            &["zeta/in", "Alpha"],
            &["b.txt", "A.txt", ".hidden", "zeta/c"],
        );
        let odd = OsString::from("-a b\nc");
        remote.write(&odd, b"");
        let mut listing = Listing::of(&remote, "");
        listing.expand("zeta");
        assert_eq!(
            listing.rows(),
            [
                "Alpha/",
                "zeta/",
                "  in/",
                "  c",
                "-a b\u{fffd}c",
                "A.txt",
                "b.txt"
            ]
        );
        listing.tree.set_show_hidden(true);
        assert!(listing.rows().contains(&".hidden".into()));
        let mut rows = listing.tree.rows().iter().filter_map(|row| row.path());
        assert!(rows.any(|path| path.as_os_str() == odd));
        assert_eq!(
            listing.tree.real_path(Path::new("zeta/c"), false),
            Some(remote.path("zeta/c"))
        );
    }

    /// The first 5,000 entries are shown, and how many more there are.
    #[test]
    fn a_large_folder_of_a_server_is_shown_in_part() {
        let Some(remote) = Remote::new() else { return };
        make(&remote, &["large", "small"], &["small/file"]);
        for number in 0..=ENTRY_LIMIT {
            fs::write(remote.path(format!("large/{number:05}")), "").unwrap();
        }
        let mut listing = Listing::of(&remote, "");
        listing.tree.set_expanded(Path::new("small"), true);
        listing.expand("large");
        let rows = listing.rows();
        assert_eq!(rows.len(), 1 + ENTRY_LIMIT + 1 + 2);
        assert_eq!(rows[1], "  00000");
        assert_eq!(rows[ENTRY_LIMIT + 1], "  … 1 more not shown");
    }

    #[test]
    fn links_of_a_server_are_followed_there() {
        let Some(remote) = Remote::new() else { return };
        make(
            &remote,
            &["site/logs/old", "outside/deep"],
            &["site/logs/today", "outside/deep/far"],
        );
        let site = remote.path("site");
        for (link, target) in [
            ("a-file", "logs/today"),
            ("b-inside", "logs"),
            ("c-outside", "../outside"),
            ("d-broken", "nowhere"),
            ("e1", "e2"),
            ("e2", "e3"),
            ("e3", "e4"),
            ("e4", "e5"),
            ("e5", "logs"),
            ("f-root", "."),
            ("g-above", "../.."),
            ("h-circle", "h-circle"),
            ("logs/up", ".."),
            ("logs/old/again", ".."),
        ] {
            symlink(target, site.join(link)).unwrap();
        }
        let mut listing = Listing::of(&remote, "site");
        let unreadable = "Cannot read link target: No such file";
        assert_eq!(
            listing.rows(),
            [
                "b-inside/ link",
                "c-outside/ link",
                "e1/ link",
                "e2/ link",
                "e3/ link",
                "e4/ link",
                "e5/ link",
                "f-root loop",
                "g-above loop",
                "logs/",
                "a-file link",
                &format!("d-broken {unreadable}"),
                &format!("h-circle {unreadable}"),
            ]
        );
        assert!(!listing.tree.set_expanded(Path::new("f-root"), true));
        listing.expand("c-outside");
        listing.expand("logs");
        listing.expand("logs/old");
        let rows = listing.rows();
        for row in ["  deep/", "  up loop", "    again loop", "  today"] {
            assert!(rows.contains(&row.into()), "{row} in {rows:?}");
        }
        // Where they are, for the warnings and for the file that opens.
        let real = |path: &str, itself| listing.tree.real_path(Path::new(path), itself);
        assert_eq!(real("a-file", false), Some(site.join("logs/today")));
        assert_eq!(real("a-file", true), Some(site.join("a-file")));
        assert_eq!(
            real("c-outside/deep", false),
            Some(remote.path("outside/deep"))
        );
        assert_eq!(real("d-broken", false), None);
        assert_eq!(real("", false), Some(site.clone()));
    }

    #[test]
    fn what_can_not_be_listed_disturbs_nothing_else() {
        let Some(remote) = Remote::new() else { return };
        make(
            &remote,
            &["site/a", "site/closed", "site/z"],
            &["site/z/file"],
        );
        let closed = remote.path("site/closed");
        let mode = |mode| {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&closed, fs::Permissions::from_mode(mode)).unwrap();
        };
        mode(0);
        let mut listing = Listing::of(&remote, "site");
        for folder in ["a", "closed", "z"] {
            listing.tree.set_expanded(Path::new(folder), true);
        }
        listing.ask();
        mode(0o755);
        // The superuser can read everything.
        if !nix::unistd::geteuid().is_root() {
            assert_eq!(
                listing.rows(),
                ["a/", "closed/", "  Permission denied", "z/", "  file"]
            );
            assert_eq!(listing.check(&["closed"]), [PathBuf::from("closed")]);
        }
        assert_eq!(listing.rows(), ["a/", "closed/", "z/", "  file"]);

        fs::rename(remote.path("site"), remote.path("gone")).unwrap();
        assert_eq!(listing.check(&["", "z"]).len(), 2);
        assert_eq!(listing.tree.root_error(), Some(NOT_FOUND));
    }

    /// A check lists what has changed, and nothing else.
    #[test]
    fn a_check_finds_what_others_changed_on_a_server() {
        let Some(remote) = Remote::new() else { return };
        make(&remote, &["one", "two", "away"], &["one/a", "two/b"]);
        symlink("one", remote.path("link")).unwrap();
        symlink("one/a", remote.path("file")).unwrap();
        let folders = ["", "one", "two"];
        let all = || folders.map(|folder| remote.path(folder));
        all().iter().for_each(|folder| settle(folder));
        let mut listing = Listing::of(&remote, "");
        listing.expand("one");
        listing.expand("two");
        assert!(listing.check(&folders).is_empty());

        remote.write("one/new", b"");
        assert_eq!(listing.check(&folders), [PathBuf::from("one")]);
        assert!(listing.rows().contains(&"  new".into()));
        settle(&remote.path("one"));
        assert_eq!(listing.check(&folders), [PathBuf::from("one")]);
        assert!(listing.check(&folders).is_empty());

        // Where a link leads to can change without a trace in its folder.
        fs::rename(remote.path("one/a"), remote.path("one/c")).unwrap();
        settle(&remote.path("one"));
        let mut listed = listing.check(&["", "two"]);
        assert_eq!(listed, [PathBuf::new()]);
        let rows = listing.rows();
        let broken = "file Cannot read link target: No such file";
        assert!(rows.contains(&broken.into()), "{rows:?}");

        fs::remove_dir_all(remote.path("two")).unwrap();
        settle(&remote.path(""));
        listed = listing.check(&["two"]);
        assert_eq!(listed, [PathBuf::from("two")]);
        assert_eq!(listing.tree.take_relists(), [PathBuf::new()]);
    }

    /// Another change can come in the same second, which leaves no sign. After
    /// that second one more listing is enough.
    #[test]
    fn a_folder_that_just_changed_is_listed_once_more() {
        let real = || PathBuf::from("/srv/site");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs() as u32;
        let first = Stamp::of_server(real(), Some(now), None);
        assert!(first.stale(&first));
        let mut early = first.clone();
        assert!(Stamp::of_server(real(), Some(now), Some(&early)).stale(&first));
        early.make_older(Duration::from_secs(3));
        let second = Stamp::of_server(real(), Some(now), Some(&early));
        assert!(!second.stale(&Stamp::of_server(real(), Some(now), None)));
        assert!(second.stale(&Stamp::of_server(real(), Some(now + 1), None)));
        // The clock of the server is a bit ahead, or the folder is old.
        assert!(Stamp::of_server(real(), Some(now + 900), None).stale(&first));
        let old = Stamp::of_server(real(), Some(now - 3 * 86_400), None);
        assert!(!old.stale(&old));
        // A server that says no time is never listed again by itself.
        let none = Stamp::of_server(real(), None, None);
        assert!(!none.stale(&none));
    }

    /// What was asked over a connection that ended gets no answer, and all of
    /// it can be asked again over the next one.
    #[test]
    fn a_listing_that_was_cut_off_changes_nothing() {
        let Some(mut remote) = Remote::new() else {
            return;
        };
        make(&remote, &["folder"], &["folder/file"]);
        let mut listing = Listing::of(&remote, "");
        remote.files().cut();
        listing.tree.set_expanded(Path::new("folder"), true);
        for folder in listing.tree.wanted() {
            listing.lister.request(folder).unwrap();
        }
        assert!(listing.check(&[""]).is_empty());
        assert_eq!(listing.rows(), ["folder/", "  loading…"]);
        listing.lister.connect(None);
        listing.tree.set_waiting(Some("Waiting for web1…".into()));
        assert_eq!(listing.rows(), ["folder/", "  Waiting for web1…"]);

        remote.connect_again();
        assert!(listing.lister.connect(Some(remote.files())));
        assert!(!listing.lister.connect(Some(remote.files())));
        listing.tree.set_waiting(None);
        let asked = listing.tree.asked();
        assert_eq!(asked, [PathBuf::new(), PathBuf::from("folder")]);
        for folder in asked {
            listing.lister.request(folder).unwrap();
        }
        listing.take();
        listing.take();
        assert_eq!(listing.rows(), ["folder/", "  file"]);
    }

    /// A large tree comes in far fewer round trips than it has folders.
    #[test]
    fn many_folders_of_a_server_are_listed_side_by_side() {
        let Some(remote) = Remote::new() else { return };
        const FOLDERS: usize = 2000;
        for number in 0..FOLDERS {
            fs::create_dir(remote.path(format!("{number:04}"))).unwrap();
        }
        remote.write("1999/last", b"");
        let listing = Listing::of(&remote, "");
        for number in 0..FOLDERS {
            let folder = format!("{number:04}").into();
            listing.lister.request(folder).unwrap();
        }
        let mut last = None;
        for _ in 0..FOLDERS {
            let until = deadline();
            let reply = loop {
                match listing.lister.poll() {
                    Some(reply) => break reply,
                    None => assert!(std::time::Instant::now() < until, "no answer"),
                }
                thread::sleep(Duration::from_millis(1));
            };
            let Reply::Listed(_, folder, listed) = reply else {
                panic!("{reply:?}");
            };
            if folder == Path::new("1999") {
                last = Some(listed.unwrap().entries.len());
            }
        }
        assert_eq!(last, Some(1));
    }
}
