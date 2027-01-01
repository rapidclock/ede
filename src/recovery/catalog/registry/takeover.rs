//! Taking over the unsaved edits of an ede that ended without a Quit.
//!
//! Such an Instance has left a [list](super::super::backup) behind, and working
//! files with the edits. Whoever finds them puts the edits on the rows of their tabs
//! as kept edits, in one change of the catalog, and removes the list then. The
//! working files stay where they are, and the rows name them from then on.
//!
//! This happens under the registry lock: when ede starts, before every change of
//! the catalog, and when [`Registry::take_over`] looks for it. So nobody closes a tab
//! or ends kept edits while there are others that belong to it.
//!
//! The change of the catalog is the one step that counts. When it fails or ede ends
//! before it, everything is done again. When ede ends after it, whoever comes next
//! finds the numbers of the edits on the rows and only removes the list.

use super::{
    Id, Image, Options, Records, Registry, Server, Session, Tab, TabAuthority, TabUpdate, Update,
    fresh_id, instance_is_live,
    maintenance::{self, Dead},
    next_generation, retarget, tabs,
};
use crate::{
    document::IoPoint,
    recovery::catalog::{
        Binding, Kept, KeptIn, Left, Placement, Publication, Record, TabKind,
        backup::{self, Entry, Found, Note, Notes},
        codec, folder,
        records::is_valid,
    },
};
use std::{
    cmp::Reverse,
    collections::{HashMap, HashSet},
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};
use unicase::UniCase;

/// The name of the sessions for edits that have no place elsewhere.
const NAME: &str = "Recovered edits";

/// What the user has to know about unsaved edits that were taken over.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Recovered {
    pub(crate) edits: Vec<RecoveredEdits>,
    /// The Instances whose list was damaged. What could be read of it is among the
    /// edits. Nobody looks at the rest again.
    pub(crate) damaged: Vec<Damaged>,
    /// Why there are edits that could not be taken over. ede tries it again.
    pub(crate) failure: Option<String>,
}

/// What an Instance has left whose list was damaged.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Damaged {
    /// The folder of the Instance.
    pub(crate) folder: PathBuf,
    /// The edits of a tab are only there. Nobody may remove the folder.
    pub(crate) is_needed: bool,
}

/// Edits that are on the row of a tab now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecoveredEdits {
    pub(crate) tab: Id,
    pub(crate) session: Id,
    /// The name of the session as the user sees it.
    pub(crate) label: String,
    pub(crate) path: PathBuf,
    pub(crate) server: Option<Server>,
    /// The tab that they were made in has other edits or is gone, so they have a
    /// new one, in a new session.
    pub(crate) is_apart: bool,
}

/// What a start of ede names, and a session may have unsaved edits to.
#[derive(Clone, Debug)]
pub(crate) enum Sought {
    /// Files, on this computer when there is no server.
    Files(Option<Server>, Vec<PathBuf>),
    Folder(Option<Server>, PathBuf),
}

/// A session with such edits.
#[derive(Clone, Debug)]
pub(crate) struct WithEdits {
    pub(crate) session: Id,
    /// The name of the session as the user sees it.
    pub(crate) label: String,
    pub(crate) at: TabAuthority,
    pub(crate) path: PathBuf,
    /// When they were backed up, if they come from an ede that ended without a Quit.
    pub(crate) time: Option<u64>,
}

/// What there is to tell, until somebody asks.
#[derive(Default)]
pub(super) struct News {
    recovered: Recovered,
    /// The last failure, which is told only once.
    failure: Option<String>,
}

impl News {
    fn note(&mut self, failure: Option<&io::Error>) {
        let failure = failure.map(io::Error::to_string);
        if failure != self.failure {
            self.recovered.failure.clone_from(&failure);
            self.failure = failure;
        }
    }
}

/// What is left to do after [`take_over`].
#[derive(Default)]
pub(super) struct Rest {
    /// What nobody needs any more, for [`maintenance::remove_dead`].
    pub(super) dead: Vec<Dead>,
    /// The rows have edits from a list that could not be removed. No row may be
    /// changed before it is: when somebody ends these edits, the list would bring
    /// them back.
    pub(super) stuck: Option<io::Error>,
}

/// An Instance that has ended and left a list.
struct Ended {
    instance: Id,
    directory: PathBuf,
    notes: Notes,
}

impl Ended {
    /// Whether the folder for these working files is not there. Then they were not
    /// needed any more when ede ended.
    fn lacks(&self, folder: &OsStr) -> bool {
        let folder = maintenance::work_folder(&self.directory).join(folder);
        let error = fs::symlink_metadata(folder).err();
        error.is_some_and(|error| error.kind() == io::ErrorKind::NotFound)
    }

    /// The rows have all that the list says.
    fn finish(&self, options: &Options) -> io::Result<()> {
        options.check(IoPoint::BackupRemoval)?;
        if self.notes.is_damaged {
            backup::set_aside(&self.directory)
        } else {
            backup::remove(&self.directory)
        }
    }
}

/// Take over from every Instance that has ended. `image` is confirmed, and
/// afterwards it is not when the disk does not confirm the change of this.
///
/// What fails is in the news and is tried again the next time.
pub(super) fn take_over(
    options: &Options,
    image: &mut Image,
    current: Id,
    news: &mut News,
) -> Rest {
    let mut rest = Rest::default();
    let mut failure = None;
    let ended = match ended(options, current, &mut failure) {
        Ok(ended) => ended,
        Err(error) => {
            news.note(Some(&error));
            return rest;
        }
    };
    if !ended.is_empty() {
        match publish(options, image, ended) {
            Ok(done) => {
                news.recovered.edits.extend(done.edits);
                let mut finished = Vec::new();
                for ended in done.ended {
                    if let Err(error) = ended.finish(options) {
                        rest.stuck = Some(error);
                    } else if ended.notes.is_damaged {
                        let kept = image.records().tabs().filter_map(|tab| tab.kind.kept());
                        news.recovered.damaged.push(Damaged {
                            is_needed: kept
                                .filter_map(Kept::left)
                                .any(|left| left.instance == ended.instance),
                            folder: ended.directory,
                        });
                    } else {
                        finished.push(ended.instance);
                    }
                }
                rest.dead = maintenance::remove_instances(options, image.records(), finished);
            }
            Err(error) => failure = Some(error),
        }
    }
    news.note(rest.stuck.as_ref().or(failure.as_ref()));
    rest
}

/// The Instances that have ended and left a list that this ede can read. Why
/// another list can not be read is the `failure`.
fn ended(
    options: &Options,
    current: Id,
    failure: &mut Option<io::Error>,
) -> io::Result<Vec<Ended>> {
    let instances = options.root.join("instances");
    let mut ended = Vec::new();
    for entry in fs::read_dir(&instances)? {
        let entry = entry?;
        let Some(instance) = entry
            .file_name()
            .to_str()
            .and_then(maintenance::parse_id)
            .filter(|instance| *instance != current)
        else {
            continue;
        };
        let directory = entry.path();
        if !backup::waits(&directory) {
            continue;
        }
        let found = match instance_is_live(&instances, instance) {
            Ok(true) => continue,
            Ok(false) => Found::read(&directory),
            Err(error) => Err(error),
        };
        match found {
            Ok(Found::Notes(notes)) => ended.push(Ended {
                instance,
                directory,
                notes,
            }),
            Ok(Found::Nothing | Found::Newer) => {}
            Err(error) => *failure = Some(error),
        }
    }
    Ok(ended)
}

/// What a confirmed change has done.
struct Done {
    ended: Vec<Ended>,
    edits: Vec<RecoveredEdits>,
}

/// Bring the rows to what the lists say.
fn publish(options: &Options, image: &mut Image, mut ended: Vec<Ended>) -> io::Result<Done> {
    let generation = next_generation(image.generation())?;
    let rows = image.records();
    let (update, edits) = Plan::new(rows, generation).make(&mut ended)?;
    if update.tabs.is_empty() {
        return Ok(Done { ended, edits });
    }
    let obsolete = update.obsolete_objects(rows);
    match image.publish(options, &update.operations(rows))? {
        Publication::Confirmed => {
            maintenance::reclaim(options, image.records(), obsolete);
            Ok(Done { ended, edits })
        }
        // It is there for everybody else, and the disk may still lose it.
        Publication::Uncertain(error) => Err(error),
    }
}

/// The rows as they become.
struct Plan<'a> {
    rows: &'a Records,
    generation: u64,
    /// The changed tabs of the catalog.
    changed: HashMap<Id, Tab>,
    /// The new sessions with their tabs.
    apart: Vec<(Session, Vec<Tab>)>,
    edits: Vec<RecoveredEdits>,
}

impl<'a> Plan<'a> {
    fn new(rows: &'a Records, generation: u64) -> Self {
        Self {
            rows,
            generation,
            changed: HashMap::new(),
            apart: Vec::new(),
            edits: Vec::new(),
        }
    }

    fn make(mut self, ended: &mut [Ended]) -> io::Result<(Update, Vec<RecoveredEdits>)> {
        // Edits that are on a row already, that somebody has ended, or that are part
        // of a later text.
        let kept = self.rows.tabs().filter_map(|tab| tab.kind.kept());
        let mut over: HashSet<Id> = kept.map(Kept::id).collect();
        let mut entries = Vec::new();
        for ended in &*ended {
            for note in &ended.notes.newest {
                match note {
                    Note::Entry(entry) if ended.lacks(OsStr::new(&entry.texts.folder)) => {}
                    Note::Entry(entry) => {
                        over.extend(&entry.kept);
                        entries.push((ended.instance, entry.clone()));
                    }
                    Note::Ended { tab, kept } => {
                        over.extend(kept);
                        self.end(*tab, kept);
                    }
                    Note::Same { .. } => {}
                }
            }
        }
        entries.retain(|(_, entry)| !over.contains(&entry.id));
        // The newest edits to a tab are those that it gets.
        entries.sort_by_key(|(_, entry)| Reverse(entry.time));
        let mut damaged = HashSet::new();
        for (instance, entry) in entries {
            if !self.place(instance, *entry)? {
                damaged.insert(instance);
            }
        }
        for ended in ended {
            ended.notes.is_damaged |= damaged.contains(&ended.instance);
        }
        let new = self.apart.into_iter().map(|(mut session, tabs)| {
            session.focus = tabs.first().map(|tab| tab.id);
            (session, tabs)
        });
        let (sessions, new): (Vec<_>, Vec<_>) = new.unzip();
        let new = new.into_iter().flatten().map(|tab| TabUpdate {
            replaces: None,
            replacement: Some(tab),
        });
        let changed = self.changed.into_values().map(|tab| TabUpdate {
            replaces: Some(tab.id),
            replacement: Some(tab),
        });
        let update = Update {
            sessions,
            tabs: changed.chain(new).collect(),
            ..Update::default()
        };
        Ok((update, self.edits))
    }

    fn tab(&self, id: Id) -> Option<&Tab> {
        self.changed.get(&id).or_else(|| self.rows.tab(id))
    }

    /// Take these kept edits off the tab, if it has one of them.
    fn end(&mut self, tab: Id, ended: &[Id]) {
        let Some(row) = self.tab(tab) else { return };
        if row
            .kind
            .kept()
            .is_some_and(|kept| ended.contains(&kept.id()))
        {
            let mut row = row.clone();
            if let TabKind::Named { kept, .. } = &mut row.kind {
                *kept = None;
            }
            self.changed.insert(tab, row);
        }
    }

    /// Put these edits on the row of their tab, or on a new one when that has
    /// others or is gone. `false` is for a note that no ede writes.
    fn place(&mut self, instance: Id, entry: Entry) -> io::Result<bool> {
        let edits = |entry: &Entry, tab: &Tab, session: &Session, is_apart| RecoveredEdits {
            tab: tab.id,
            session: session.id,
            label: session.label(),
            path: match &tab.kind {
                TabKind::Named { path, .. } => path.clone(),
                _ => entry.path.clone(),
            },
            server: session.server.clone(),
            is_apart,
        };
        if let Some(tab) = self.with(instance, &entry) {
            if !self.fits(&tab) {
                return Ok(false);
            }
            if let Some(session) = self.rows.session(tab.session) {
                self.edits.push(edits(&entry, &tab, session, false));
            }
            self.changed.insert(tab.id, tab);
            return Ok(true);
        }
        // A rename in ede changes the row, and the edits can be older than that.
        let renamed = self.tab(entry.tab).and_then(|tab| match &tab.kind {
            TabKind::Named { path, .. } if self.is_near(tab, &entry) => Some(path.clone()),
            _ => None,
        });
        let path = renamed.unwrap_or_else(|| entry.path.clone());
        let mut tab = Tab {
            id: fresh_id(self.rows)?,
            // Both follow.
            session: Id::default(),
            order: 0,
            membership: self.generation,
            placement: Placement::Ungrouped,
            kind: TabKind::Named {
                path: path.clone(),
                diagnostic: String::new(),
                kept: Some(Box::new(kept(instance, &entry, &path))),
            },
            view: entry.view,
        };
        if !self.fits(&tab) {
            return Ok(false);
        }
        let has = |tab: &Tab| match &tab.kind {
            TabKind::Named { path: other, .. } => other.as_os_str() == path.as_os_str(),
            _ => false,
        };
        let is_free = |(session, tabs): &(Session, Vec<Tab>)| {
            retarget::is_same_computer(session.server.as_ref(), entry.server.as_ref())
                && !tabs.iter().any(has)
        };
        let place = match self.apart.iter().position(is_free) {
            Some(place) => place,
            None => {
                let session = self.session(entry.server.clone())?;
                self.apart.push((session, Vec::new()));
                self.apart.len() - 1
            }
        };
        let (session, tabs) = &mut self.apart[place];
        tab.session = session.id;
        tab.order = tabs
            .last()
            .map_or(Ok(0), |tab| tabs::order_after(tab.order))?;
        self.edits.push(edits(&entry, &tab, session, true));
        tabs.push(tab);
        Ok(true)
    }

    /// Whether the tab is on the computer where these edits were made.
    fn is_near(&self, tab: &Tab, entry: &Entry) -> bool {
        let server = self.rows.server(tab.session);
        retarget::is_same_computer(server, entry.server.as_ref())
    }

    /// The tab of these edits with them, unless they would displace others.
    fn with(&self, instance: Id, entry: &Entry) -> Option<Tab> {
        let mut tab = self.tab(entry.tab)?.clone();
        if !self.is_near(&tab, entry) {
            return None;
        }
        let TabKind::Named { path, kept: on, .. } = &mut tab.kind else {
            return None;
        };
        if on.as_ref().is_some_and(|on| !entry.kept.contains(&on.id())) {
            return None;
        }
        *on = Some(Box::new(kept(instance, entry, path)));
        tab.view = entry.view.or(tab.view);
        Some(tab)
    }

    /// Whether the catalog can have this tab.
    fn fits(&self, tab: &Tab) -> bool {
        let is_file = tab
            .view
            .is_none_or(|view| matches!(view.binding, Binding::Named(_)));
        let record = Record::Tab(tab.clone());
        is_file
            && is_valid(&record, self.generation, false)
            && codec::write_record(&mut io::sink(), record).is_ok()
    }

    /// A new session for edits on `server`, or on this computer.
    fn session(&self, server: Option<Server>) -> io::Result<Session> {
        let new = self.apart.iter().map(|(session, _)| session);
        let sessions = self.rows.sessions().chain(new);
        let names = sessions.clone().filter_map(|session| session.name.as_ref());
        let names: HashSet<_> = names.map(UniCase::new).collect();
        let is_taken = |name: &str| names.iter().any(|other| *other == UniCase::new(name));
        let ordinal = sessions.map(|session| session.ordinal).max();
        Ok(Session {
            id: fresh_id(self.rows)?,
            ordinal: tabs::order_after(ordinal.unwrap_or(0))?,
            created: self.generation,
            name: Some(folder::unique_name(NAME, is_taken)),
            membership: self.generation,
            focus: None,
            folder: None,
            server,
        })
    }
}

/// These edits as the row of a tab for the file `path` has them.
fn kept(instance: Id, entry: &Entry, path: &Path) -> Kept {
    Kept {
        texts: KeptIn::Left(Left {
            id: entry.id,
            instance,
            texts: entry.texts.clone(),
            time: entry.time,
        }),
        format: entry.texts.format,
        noted: entry.noted_at(path),
    }
}

impl Registry {
    /// Look whether another Instance has ended and left unsaved edits.
    pub(crate) fn take_over(&mut self) -> io::Result<()> {
        // Most of the time there is none, and then nobody has to wait.
        let instances = self.options.root.join("instances");
        let others = fs::read_dir(&instances)?.filter_map(Result::ok);
        let own = self.directory();
        let mut others = others.map(|entry| entry.path()).filter(|path| *path != own);
        if !others.any(|directory| backup::waits(&directory)) {
            return Ok(());
        }
        let mut catalog = self.catalog.verify()?;
        let rest = take_over(&self.options, &mut catalog, self.instance, &mut self.news);
        drop(catalog);
        maintenance::remove_dead(self.options.clone(), rest.dead);
        Ok(())
    }

    /// The sessions with unsaved edits to what is `sought`, those with the newest
    /// first. Those that the user had kept at Quit come last.
    pub(crate) fn with_edits(&self, sought: &Sought) -> io::Result<Vec<WithEdits>> {
        let catalog = self.catalog.verify()?;
        let records = catalog.records();
        let is_on = |session: &Session, server: &Option<Server>| match (&session.server, server) {
            (None, None) => true,
            (Some(one), Some(other)) => one.is_same(other),
            _ => false,
        };
        let is_sought = |session: &Session, path: &Path| match sought {
            Sought::Files(server, files) => {
                let is_it = |file: &PathBuf| path.as_os_str() == file.as_os_str();
                is_on(session, server) && files.iter().any(is_it)
            }
            Sought::Folder(server, root) => {
                let folder = session.folder.as_ref();
                is_on(session, server) && folder.is_some_and(|folder| folder.root == *root)
            }
        };
        let sessions: HashMap<Id, &Session> = records
            .sessions()
            .map(|session| (session.id, session))
            .collect();
        let found = records.tabs().filter_map(|tab| {
            let TabKind::Named { path, kept, .. } = &tab.kind else {
                return None;
            };
            let kept = kept.as_ref()?;
            let session = sessions.get(&tab.session)?;
            is_sought(session, path).then(|| WithEdits {
                session: session.id,
                label: session.label(),
                at: TabAuthority::from(tab),
                path: path.clone(),
                time: match &kept.texts {
                    KeptIn::Left(left) => Some(left.time),
                    KeptIn::Stored { .. } => None,
                },
            })
        });
        let mut found: Vec<_> = found.collect();
        found.sort_by_key(|edits| Reverse(edits.time));
        Ok(found)
    }

    /// What was taken over since this was asked the last time, if there is
    /// something to tell.
    pub(crate) fn recovered(&mut self) -> Option<Recovered> {
        let recovered = std::mem::take(&mut self.news.recovered);
        (recovered != Recovered::default()).then_some(recovered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        document::{Folder, Format, LeftText, LeftTexts, Noted},
        recovery::{
            View,
            catalog::{
                NamedVersion, SavedView,
                backup::Numbered,
                registry::{
                    Change, NewTab, TabAuthority, TabChange,
                    closing::tests::{batch, create, options},
                    ede_0_4,
                },
            },
            profile::{create_session, transact, transact_tab},
        },
        ssh::address::Kind,
        test_support::FailsAt,
    };
    use std::{
        sync::Arc,
        thread,
        time::{Duration, Instant},
    };

    const FILE: &str = "/srv/app.conf";

    /// A profile with a tab of a file in a session of its own.
    struct Work {
        _root: tempfile::TempDir,
        options: Options,
        faults: Arc<FailsAt>,
        /// The window that takes over.
        here: Option<Registry>,
        tab: Tab,
    }

    /// What there is to know about unsaved edits.
    struct Edits {
        id: u128,
        tab: Tab,
        path: PathBuf,
        server: Option<Server>,
        kept: Vec<Id>,
        time: u64,
    }

    impl Work {
        fn new() -> Self {
            Self::on(None)
        }

        fn on(server: Option<Server>) -> Self {
            let root = tempfile::tempdir().unwrap();
            let faults = Arc::new(FailsAt::default());
            let options = Options {
                faults: Some(faults.clone()),
                ..options(root.path())
            };
            let mut here = Registry::open(options.clone()).unwrap();
            let session = create_session(&mut here, "work".into(), None, server).unwrap();
            let tab = add(&mut here, session, FILE);
            Self {
                _root: root,
                options,
                faults,
                here: Some(here),
                tab,
            }
        }

        fn here(&mut self) -> &mut Registry {
            self.here.as_mut().unwrap()
        }

        fn open(&self) -> Registry {
            Registry::open(self.options.clone()).unwrap()
        }

        fn edits(&self, id: u128) -> Edits {
            Edits {
                id,
                tab: self.tab.clone(),
                path: FILE.into(),
                server: None,
                kept: Vec::new(),
                time: id as u64,
            }
        }

        fn rows(&mut self) -> Records {
            self.here().saved()
        }

        /// The number of the kept edits on the row of the tab, and where they are.
        fn kept(&mut self) -> Option<(u128, PathBuf)> {
            let tab = self.tab.id;
            kept_on(self.rows().tab(tab)?)
        }

        /// The sessions for edits without a place, with their files.
        fn apart(&mut self) -> Vec<(String, Vec<(u128, PathBuf)>)> {
            let rows = self.rows();
            let apart = rows
                .sessions()
                .filter(|session| session.label().contains(NAME));
            apart
                .map(|session| {
                    let tabs = rows.tabs().filter(|tab| tab.session == session.id);
                    (session.label(), tabs.filter_map(kept_on).collect())
                })
                .collect()
        }

        /// The folders with working files in the profile, without those of `here`.
        fn folders(&self) -> Vec<String> {
            let own = self.here.as_ref().map(Registry::directory);
            let instances = fs::read_dir(self.options.root.join("instances")).unwrap();
            let instances = instances.map(|entry| entry.unwrap().path());
            let mut names: Vec<_> = instances
                .filter(|path| Some(path) != own.as_ref())
                .filter_map(|path| fs::read_dir(path.join("work")).ok())
                .flatten()
                .map(|folder| folder.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }

        fn wait_for_folders(&self, names: &[&str]) {
            let end = Instant::now() + Duration::from_secs(10);
            while self.folders() != names {
                assert!(Instant::now() < end, "{:?}", self.folders());
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    fn web1() -> Server {
        Server {
            name: "web1".into(),
            user: None,
            port: None,
            kind: Kind::Other,
        }
    }

    fn kept_on(tab: &Tab) -> Option<(u128, PathBuf)> {
        let TabKind::Named { path, kept, .. } = &tab.kind else {
            return None;
        };
        Some((kept.as_ref()?.id().0, path.clone()))
    }

    fn add(registry: &mut Registry, session: Id, path: &str) -> Tab {
        let add = TabChange::Add {
            session,
            id: Id::fresh().unwrap(),
            kind: NewTab::Named(path.into()),
        };
        transact_tab(registry, add).unwrap()
    }

    fn folder(registry: &Registry, id: u128) -> Arc<Folder> {
        let folder = tempfile::Builder::new()
            .prefix(&format!("ede-{id}"))
            .rand_bytes(0)
            .tempdir_in(registry.work())
            .unwrap();
        fs::write(folder.path().join("text"), "").unwrap();
        Arc::new(Folder::new(folder))
    }

    fn entry(edits: Edits) -> Entry {
        let text = LeftText {
            page: 0,
            height: 1,
            bytes: 0,
            lines: 0,
        };
        Entry {
            id: Id(edits.id),
            tab: edits.tab.id,
            session: edits.tab.session,
            texts: LeftTexts {
                folder: format!("ede-{}", edits.id),
                bytes: 0,
                lines: 0,
                pages: 1,
                page_bytes: (65536, 16384),
                base: text,
                text,
                cut: None,
                format: Format::default(),
            },
            noted: Noted {
                resolved: edits.path.clone(),
                moved: false,
                len: 4,
                modified: 5,
                mode: 0o100644,
                owner: (1, 1),
                here: None,
            },
            path: edits.path,
            server: edits.server,
            kept: edits.kept,
            view: Some(SavedView {
                binding: Binding::Named(NamedVersion {
                    device: 1,
                    inode: 2,
                    len: 3,
                    modified: (4, 5),
                    changed: (6, 7),
                }),
                view: View {
                    caret: edits.id as u64,
                    ..View::default()
                },
            }),
            time: edits.time,
        }
    }

    fn back_up(registry: &Registry, edits: Edits) {
        let folder = folder(registry, edits.id);
        note(registry, Note::Entry(Box::new(entry(edits))), Some(folder));
    }

    fn note(registry: &Registry, note: Note, folder: Option<Arc<Folder>>) {
        let list = registry.backup();
        let number = list.number();
        let note = Numbered {
            number,
            note,
            folder,
        };
        list.add(vec![note]).unwrap();
    }

    fn end_of(registry: &Registry, tab: Id, kept: &[u128]) {
        let kept = kept.iter().map(|id| Id(*id)).collect();
        note(registry, Note::Ended { tab, kept }, None);
    }

    fn file(id: u128) -> (u128, PathBuf) {
        (id, FILE.into())
    }

    /// C20: ede 0.4 refuses a profile in which unsaved edits wait or are on a row, and
    /// leaves it as it is. It reads one in which they have ended.
    #[test]
    fn ede_0_4_refuses_a_profile_with_edits() {
        let mut work = Work::new();
        let options = work.options.clone();
        let refused = || {
            let read = || fs::read(options.root.join("catalog")).unwrap();
            let bytes = read();
            let error = ede_0_4::upgrade_locked(&options).unwrap_err();
            assert!(read() == bytes);
            error.to_string()
        };
        let there = work.open();
        back_up(&there, work.edits(1));
        there.kill();
        work.here = None;
        let left = "Unsupported recovery catalog; existing data retained";
        assert_eq!(refused(), left);
        assert_eq!(work.folders(), ["ede-1"]);

        work.here = Some(work.open());
        assert_eq!(work.kept(), Some(file(1)));
        work.here = None;
        assert_eq!(refused(), "Unknown session tab kind");
        assert_eq!(work.folders(), ["ede-1"]);

        let mut here = work.open();
        let at = TabAuthority::from(here.saved().tab(work.tab.id).unwrap());
        let ended = vec![Id(1)];
        transact_tab(&mut here, TabChange::EndKept { at, ended }).unwrap();
        drop(here);
        ede_0_4::upgrade_locked(&options).unwrap();
        work.wait_for_folders(&[]);
    }

    /// C11, C13, C14: what becomes of edits depends on what the row has by then.
    #[test]
    fn edits_go_on_their_row_or_apart_from_it() {
        let mut work = Work::new();
        // The row has nothing.
        let ended = work.open();
        back_up(&ended, work.edits(1));
        ended.kill();
        work.here().take_over().unwrap();
        assert_eq!(work.kept(), Some(file(1)));
        let row = work.rows().tab(work.tab.id).unwrap().clone();
        assert_eq!(row.membership, work.tab.membership);
        assert_eq!(row.view.unwrap().view.caret, 1);
        let news = work.here().recovered().unwrap();
        assert_eq!(news.edits.len(), 1);
        assert_eq!(news.edits[0].label, "work");
        assert!(!news.edits[0].is_apart);
        assert_eq!(work.here().recovered(), None);
        // It has a part of this text.
        let ended = work.open();
        let kept = vec![Id(7), Id(1)];
        back_up(
            &ended,
            Edits {
                kept,
                ..work.edits(2)
            },
        );
        ended.kill();
        work.here().take_over().unwrap();
        assert_eq!(work.kept(), Some(file(2)));
        work.wait_for_folders(&["ede-2"]);
        // It has something else.
        let ended = work.open();
        back_up(&ended, work.edits(3));
        ended.kill();
        work.here().take_over().unwrap();
        assert_eq!(work.kept(), Some(file(2)));
        let first = ("Recovered edits".to_owned(), vec![file(3)]);
        assert_eq!(work.apart(), std::slice::from_ref(&first));
        let news = work.here().recovered().unwrap();
        assert!(
            news.edits
                .iter()
                .any(|edits| edits.is_apart && edits.label == NAME)
        );
        // It has exactly this text, or had it once.
        let ended = work.open();
        note(
            &ended,
            Note::Same {
                tab: work.tab.id,
                kept: Id(1),
            },
            None,
        );
        ended.kill();
        work.here().take_over().unwrap();
        assert_eq!(work.kept(), Some(file(2)));
        // The edits have ended, and others have not.
        let ended = work.open();
        end_of(&ended, work.tab.id, &[1]);
        ended.kill();
        work.here().take_over().unwrap();
        assert_eq!(work.kept(), Some(file(2)));
        let ended = work.open();
        end_of(&ended, work.tab.id, &[1, 2]);
        ended.kill();
        work.here().take_over().unwrap();
        assert_eq!(work.kept(), None);
        assert_eq!(work.apart(), std::slice::from_ref(&first));
        work.wait_for_folders(&["ede-3"]);
        // The tab is gone.
        let ended = work.open();
        back_up(&ended, work.edits(4));
        let at = TabAuthority::from(&work.tab);
        let remove = TabChange::Remove {
            at,
            content: None,
            kept: Vec::new(),
        };
        transact(work.here(), Change::Tab(remove)).unwrap();
        ended.kill();
        work.here().take_over().unwrap();
        let second = ("Recovered edits (2)".to_owned(), vec![file(4)]);
        assert_eq!(work.apart(), [first, second]);
        work.wait_for_folders(&["ede-3", "ede-4"]);
    }

    /// C13: of several texts for one file the newest is on the row. Each other one
    /// has a session, and so has each computer.
    #[test]
    fn each_text_has_a_place() {
        let mut work = Work::new();
        let session = create(work.here(), "recovered EDITS");
        add(work.here(), session.id, "/other");
        let mut ended = Vec::new();
        for (id, time) in [(1, 30), (2, 40), (3, 10), (4, 20)] {
            let one = work.open();
            back_up(
                &one,
                Edits {
                    time,
                    ..work.edits(id)
                },
            );
            ended.push(one);
        }
        let mut gone = work.tab.clone();
        gone.id = Id(99);
        for (id, path, server) in [
            (5, "/a", Some(web1())),
            (6, "/b", Some(web1())),
            (7, "/a", None),
        ] {
            gone.id = Id(100 + id);
            back_up(
                &ended[0],
                Edits {
                    path: path.into(),
                    tab: gone.clone(),
                    server,
                    ..work.edits(id)
                },
            );
        }
        for ended in ended {
            ended.kill();
        }
        work.here().take_over().unwrap();
        assert_eq!(work.kept(), Some(file(2)));
        let a = |id| (id, PathBuf::from("/a"));
        let expected = [
            ("Recovered edits (2)".to_owned(), vec![file(1), a(7)]),
            ("Recovered edits (3)".to_owned(), vec![file(4)]),
            ("Recovered edits (4)".to_owned(), vec![file(3)]),
            (
                "Recovered edits (5) @ web1".to_owned(),
                vec![(6, "/b".into()), a(5)],
            ),
        ];
        assert_eq!(work.apart(), expected);
        // Once.
        work.here = None;
        work.here = Some(work.open());
        assert_eq!(work.apart(), expected);
        assert_eq!(work.here().recovered(), None);
        let names = [
            "ede-1", "ede-2", "ede-3", "ede-4", "ede-5", "ede-6", "ede-7",
        ];
        work.wait_for_folders(&names);
    }

    /// A tab whose file was renamed in ede keeps the new name, and so do edits that
    /// find others on it.
    #[test]
    fn edits_follow_a_rename() {
        let mut work = Work::new();
        let ended = [work.open(), work.open()];
        for (id, ended) in [2, 1].into_iter().zip(&ended) {
            back_up(ended, work.edits(id));
        }
        let spellings = vec![(PathBuf::from("/srv"), PathBuf::from("/new"))];
        let change = Change::RetargetPaths {
            spellings,
            server: None,
        };
        transact(work.here(), change).unwrap();
        ended.into_iter().for_each(Registry::kill);
        work.here().take_over().unwrap();
        let renamed = PathBuf::from("/new/app.conf");
        let (on_row, apart) = (work.kept().unwrap(), work.apart());
        assert_eq!(on_row.1, renamed);
        let other = 3 - on_row.0;
        let named = vec![(other, renamed.clone())];
        assert_eq!(apart, [("Recovered edits".to_owned(), named)]);
        let rows = work.rows();
        let kept = rows.tab(work.tab.id).unwrap().kind.kept().unwrap();
        assert_eq!(kept.noted.resolved, renamed);
    }

    /// C11: whatever fails or stops, every edit is there once in the end, and no
    /// folder is removed that is needed.
    #[test]
    fn taking_over_can_be_interrupted() {
        for point in [
            IoPoint::Publish,
            IoPoint::JournalWrite,
            IoPoint::JournalSync,
            IoPoint::BackupRemoval,
        ] {
            let mut work = Work::new();
            let ended = work.open();
            back_up(&ended, work.edits(1));
            let gone = Tab {
                id: Id(99),
                ..work.tab.clone()
            };
            back_up(
                &ended,
                Edits {
                    tab: gone,
                    ..work.edits(2)
                },
            );
            let directory = ended.directory();
            ended.kill();
            work.faults.set(Some(point));
            let _ = work.here().take_over();
            assert_eq!(work.folders(), ["ede-1", "ede-2"], "{point:?}");
            assert!(backup::waits(&directory), "{point:?}");
            let reason = work.here().recovered().unwrap().failure.unwrap();
            assert_eq!(reason, "No space left on device");
            // Told once.
            let _ = work.here().take_over();
            assert!(work.here().recovered().is_none(), "{point:?}");
            // Another one starts meanwhile, and this one goes on or is killed.
            if let Ok(other) = Registry::open(work.options.clone()) {
                other.kill();
            }
            assert_eq!(work.folders(), ["ede-1", "ede-2"], "{point:?}");
            work.faults.set(None);
            work.here().take_over().unwrap();
            assert!(!backup::waits(&directory), "{point:?}");
            assert_eq!(work.kept(), Some(file(1)), "{point:?}");
            let apart = [("Recovered edits".to_owned(), vec![file(2)])];
            assert_eq!(work.apart(), apart, "{point:?}");
            work.here.take().unwrap().kill();
            work.here = Some(work.open());
            assert_eq!(work.kept(), Some(file(1)), "{point:?}");
            assert_eq!(work.apart(), apart, "{point:?}");
            assert_eq!(work.folders(), ["ede-1", "ede-2"], "{point:?}");
        }
    }

    /// C12: before a change, so that nobody closes a tab without the edits that
    /// belong to it.
    #[test]
    fn a_change_comes_after_what_was_left_behind() {
        let mut work = Work::new();
        let ended = work.open();
        back_up(&ended, work.edits(1));
        ended.kill();
        let session = work.tab.session;
        let survey = work.here().close_survey(session).unwrap();
        let close = batch(&survey, None);
        let error = transact(work.here(), close).unwrap_err();
        assert!(error.to_string().contains("changed"), "{error}");
        assert_eq!(work.kept(), Some(file(1)));
        // A window that knows of these edits ends them together with its own.
        let ended = work.open();
        let kept = vec![Id(1)];
        back_up(
            &ended,
            Edits {
                kept,
                ..work.edits(2)
            },
        );
        ended.kill();
        let at = TabAuthority::from(&work.tab);
        let ended = vec![Id(1)];
        let end = TabChange::EndKept { at, ended };
        transact(work.here(), Change::Tab(end)).unwrap_err();
        assert_eq!(work.kept(), Some(file(2)));
        // Without it the list could bring back what the user discards.
        let ended = work.open();
        end_of(&ended, work.tab.id, &[2]);
        ended.kill();
        work.faults.set(Some(IoPoint::BackupRemoval));
        let session = work.tab.session;
        let create = Change::Tab(TabChange::Add {
            session,
            id: Id::fresh().unwrap(),
            kind: NewTab::Named("/other".into()),
        });
        let error = transact(work.here(), create).unwrap_err();
        assert_eq!(error.to_string(), "No space left on device");
        assert_eq!(work.kept(), None);
    }

    /// C15: what can not be read does not take the rest with it, and nothing of it
    /// is removed.
    #[test]
    fn a_damaged_list_is_set_aside() {
        let mut work = Work::new();
        let ended = work.open();
        back_up(&ended, work.edits(1));
        back_up(
            &ended,
            Edits {
                path: "relative".into(),
                tab: Tab {
                    id: Id(98),
                    ..work.tab.clone()
                },
                ..work.edits(2)
            },
        );
        let directory = ended.directory();
        let newer = work.open();
        ended.kill();
        back_up(&newer, work.edits(3));
        let of_newer = newer.directory();
        let path = of_newer.join("backup");
        newer.kill();
        let mut bytes = fs::read(&path).unwrap();
        bytes[7] += 1;
        fs::write(&path, &bytes).unwrap();
        work.here().take_over().unwrap();
        let news = work.here().recovered().unwrap();
        // The edits that could be read are in the same folder.
        let damaged = Damaged {
            folder: directory.clone(),
            is_needed: true,
        };
        assert_eq!(news.damaged, [damaged]);
        assert_eq!(news.edits.len(), 1);
        assert_eq!(work.kept(), Some(file(1)));
        // Nobody looks at it again, whoever ends the edits.
        let at = TabAuthority::from(&work.tab);
        let ended = vec![Id(1)];
        let end = TabChange::EndKept { at, ended };
        transact(work.here(), Change::Tab(end)).unwrap();
        work.wait_for_folders(&["ede-2", "ede-3"]);
        work.here.take();
        work.here = Some(work.open());
        assert_eq!(work.kept(), None);
        assert_eq!(work.here().recovered(), None);
        // What this start cleans up goes on a thread of its own.
        thread::sleep(Duration::from_millis(100));
        assert_eq!(work.folders(), ["ede-2", "ede-3"]);
        assert!(directory.join("backup.damaged").exists());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    /// C15: nothing of the list can be read, so no tab needs what its Instance left. What
    /// another one left is in a folder of its own.
    #[test]
    fn a_folder_that_no_tab_needs_can_go() {
        let mut work = Work::new();
        let ended = work.open();
        back_up(&ended, work.edits(1));
        let directory = ended.directory();
        let other = work.open();
        ended.kill();
        back_up(&other, work.edits(2));
        other.kill();
        let path = directory.join("backup");
        let mut bytes = fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        // Another note comes after it, so it had been written.
        bytes.extend(bytes[8..].to_vec());
        fs::write(&path, &bytes).unwrap();
        work.here().take_over().unwrap();
        let news = work.here().recovered().unwrap();
        assert_eq!((work.kept(), news.edits.len()), (Some(file(2)), 1));
        let damaged = Damaged {
            folder: directory,
            is_needed: false,
        };
        assert_eq!(news.damaged, [damaged]);
    }

    /// Edits whose folder is not there were not needed any more.
    #[test]
    fn edits_without_a_folder_mean_nothing() {
        let mut work = Work::new();
        let ended = work.open();
        back_up(&ended, work.edits(1));
        fs::remove_dir_all(ended.work()).unwrap();
        ended.kill();
        work.here().take_over().unwrap();
        assert_eq!(work.kept(), None);
        assert_eq!(work.here().recovered(), None);
        assert_eq!(work.apart(), []);
    }

    /// C8, C20: an Instance that ends without a decision about its edits leaves
    /// them, and the form of the catalog that older versions refuse.
    #[test]
    fn edits_stay_when_nobody_has_decided() {
        let is_old = |work: &Work| {
            let catalog = fs::read(work.options.root.join("catalog")).unwrap();
            catalog.starts_with(b"EDECAT02")
        };
        let mut work = Work::new();
        let there = work.open();
        back_up(&there, work.edits(1));
        // Not in the list, so nobody needs it.
        std::mem::forget(folder(&there, 9));
        let directory = there.directory();
        // The last one to end is not the one that has left something.
        let first = work.here.take().unwrap();
        drop(there);
        assert!(backup::waits(&directory));
        assert_eq!(work.folders(), ["ede-1", "work"][..1]);
        drop(first);
        assert!(!is_old(&work));
        work.here = Some(work.open());
        assert_eq!(work.kept(), Some(file(1)));
        // Somebody has decided, and nothing of it is left.
        let at = TabAuthority::from(&work.tab);
        let ended = vec![Id(1)];
        let end = TabChange::EndKept { at, ended };
        transact(work.here(), Change::Tab(end)).unwrap();
        work.wait_for_folders(&[]);
        work.here.take();
        assert!(is_old(&work));
        let left = fs::read_dir(work.options.root.join("instances")).unwrap();
        assert_eq!(left.count(), 0);
    }
}
