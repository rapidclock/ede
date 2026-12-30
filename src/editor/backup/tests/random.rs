//! Unsaved edits in random orders of everything that can happen to them.

use super::*;
use crate::{
    command::Movement,
    editor::shared::{EntryKind, EntryRequest, MoveRequest},
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    os::unix::fs::MetadataExt,
};

type Key = (Id, String);

/// What a crash can bring back of a tab.
#[derive(Clone, Debug, Eq, PartialEq)]
enum State {
    /// Nothing, or the kept edits that the tab had before.
    Same,
    Text(String),
}

/// Kept edits in the profile.
#[derive(Clone, Debug)]
struct Kept {
    number: u64,
    at: Key,
    text: String,
    /// What the file had when they were made.
    base: String,
    /// A save of the file as it was without them was cut off.
    may_have_ended: bool,
    /// A crash in the middle of a save can leave the same text once more.
    may_stay: bool,
}

/// What a window has in a tab that it has shown.
#[derive(Clone, Debug)]
struct Tab {
    text: String,
    /// What the file had when the window last read or wrote it.
    base: String,
    /// The kept edits that the text comes from.
    from: Option<Kept>,
    /// The last one is what the tab has now, those before may be all that the disk
    /// has of it.
    may: Vec<State>,
}

impl Tab {
    fn state(&self) -> State {
        let is_kept = self
            .from
            .as_ref()
            .is_some_and(|kept| kept.text == self.text);
        match is_kept || self.text == self.base {
            true => State::Same,
            false => State::Text(self.text.clone()),
        }
    }

    fn has_now(&mut self, text: String) {
        self.text = text;
        self.may.push(self.state());
    }
}

/// Whether nothing but words at the start was added to `before`.
fn is_made_from(text: &str, before: &str) -> bool {
    let added = text.strip_suffix(before);
    added.is_some_and(|added| added.is_empty() || added.ends_with(' '))
}

struct Open {
    number: u64,
    window: Window,
    tabs: HashMap<Key, Tab>,
    /// Files that were written again with the text that they had. A tab that has read
    /// them before can not save.
    written_again: HashSet<String>,
}

struct Play {
    place: Place,
    seed: u64,
    count: u64,
    /// What each file has now.
    files: BTreeMap<String, String>,
    /// The number that the disk has for each.
    inodes: HashMap<String, u64>,
    /// Every text that each file or one of its tabs ever had.
    texts: HashMap<String, HashSet<String>>,
    kept: Vec<Kept>,
    /// Those that were saved, discarded or replaced since.
    ended: Vec<Kept>,
    open: Vec<Open>,
    /// The tabs for which the user has discarded kept edits beside their text in the
    /// quit that goes on.
    kept_too: Vec<Key>,
    /// The tabs of windows that were killed since the last look at the profile.
    dead: Vec<(Key, Tab)>,
    log: Vec<String>,
}

impl Drop for Play {
    fn drop(&mut self) {
        if thread::panicking() {
            let recent = self.log.len().saturating_sub(200);
            eprintln!("kept: {:#?}\n{:#?}", self.kept, &self.log[recent..]);
        }
    }
}

impl Play {
    fn new(seed: u64) -> Self {
        let place = Place::new();
        fs::create_dir(place.path("files")).unwrap();
        let mut play = Self {
            place,
            seed: seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1,
            count: 0,
            files: BTreeMap::new(),
            inodes: HashMap::new(),
            texts: HashMap::new(),
            kept: Vec::new(),
            ended: Vec::new(),
            open: Vec::new(),
            kept_too: Vec::new(),
            dead: Vec::new(),
            log: Vec::new(),
        };
        for name in ["a", "b", "c", "d"] {
            play.write(name, format!("{name} file"));
        }
        play.files(None);
        play.start_in_folder();
        play
    }

    fn random(&mut self, bound: usize) -> usize {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        (self.seed % bound as u64) as usize
    }

    fn one_of<T: Clone>(&mut self, all: &[T]) -> Option<T> {
        let at = self.random(all.len().max(1));
        all.get(at).cloned()
    }

    fn number(&mut self) -> u64 {
        self.count += 1;
        self.count
    }

    fn log(&mut self, text: impl Into<String>) {
        let text = text.into();
        eprintln!("LOG {text}");
        self.log.push(text);
    }

    #[track_caller]
    fn fail(&self, text: &str) -> ! {
        panic!("{text}");
    }

    fn write(&mut self, name: &str, text: String) {
        fs::write(self.path(name), &text).unwrap();
        self.texts
            .entry(name.into())
            .or_default()
            .insert(text.clone());
        self.files.insert(name.into(), text);
    }

    fn path(&self, name: &str) -> PathBuf {
        self.place.path("files").join(name)
    }

    /// `ede` with some files, or with the folder in which they are.
    fn start(&mut self) {
        let names: Vec<_> = self.files.keys().cloned().collect();
        let count = self.random(4);
        match count {
            3 => self.start_in_folder(),
            _ => self.start_with(Startup {
                paths: names[..count].iter().map(|name| self.path(name)).collect(),
                ..Startup::default()
            }),
        }
    }

    fn start_in_folder(&mut self) {
        self.start_with(Startup {
            folder: Some(self.place.path("files")),
            ..Startup::default()
        });
    }

    fn start_with(&mut self, startup: Startup) {
        let number = self.number();
        let (paths, folder) = (&startup.paths, &startup.folder);
        self.log(format!("window {number} starts with {paths:?}, {folder:?}"));
        let mut window = self.place.start_with(startup);
        window.local.awake_limit = 2;
        window.may_fail = true;
        self.open.push(Open {
            number,
            window,
            tabs: HashMap::new(),
            written_again: HashSet::new(),
        });
    }

    /// The sessions of the profile.
    fn sessions(&self, at: usize) -> Vec<(Id, String)> {
        let shared = self.open[at].window.local.shared.as_ref().unwrap();
        let sessions = shared.profile().call(|registry| registry.page(None));
        let sessions = sessions.unwrap().into_iter();
        sessions.map(|row| (row.id, row.label())).collect()
    }

    fn label(&self, at: usize, id: Id) -> String {
        let sessions = self.sessions(at);
        let session = sessions.into_iter().find(|session| session.0 == id);
        session.map_or_else(|| "a session that is gone".into(), |(_, label)| label)
    }

    /// Show some session in this window.
    fn select(&mut self, at: usize) -> Option<Id> {
        let sessions = self.sessions(at);
        let (session, label) = self.one_of(&sessions)?;
        let window = &mut self.open[at].window;
        window.act(Action::SelectSession(session));
        window.settle();
        let is_shown = window.local.session_scope() == Some(session);
        let number = self.open[at].number;
        self.log(format!("window {number} shows {label}: {is_shown}"));
        is_shown.then_some(session)
    }

    /// Show some tab in this window, and take over into the model what it has.
    fn show(&mut self, at: usize) -> Option<Key> {
        let session = match self.random(3) {
            0 => self.select(at)?,
            _ => self.open[at].window.local.session_scope()?,
        };
        let labels = self.open[at].window.labels();
        let labels: Vec<_> = labels
            .into_iter()
            .filter(|label| self.files.contains_key(label))
            .collect();
        let name = self.one_of(&labels)?;
        let key = (session, name);
        self.look(at, &key).then_some(key)
    }

    /// Show this tab, and hold its text against the model. `false` when another window
    /// has just moved it elsewhere.
    #[track_caller]
    fn look(&mut self, at: usize, key: &Key) -> bool {
        let window = &mut self.open[at].window;
        // Another window has just renamed it, and this one does not know yet.
        if !window.labels().contains(&key.1) {
            self.log("it has another name here");
            return false;
        }
        let text = window.text(&key.1);
        let shown = window.local.tab.screen.tab;
        let shown = shown.and_then(|tab| window.local.tabs.with_id(tab));
        if shown.is_none_or(|tab| tab.scope != Some(key.0) || *tab.label != *key.1) {
            self.log("it is elsewhere");
            return false;
        }
        let number = self.open[at].number;
        let session = self.label(at, key.0);
        let name = &key.1;
        self.log(format!(
            "window {number} has {text:?} in {name} of {session}"
        ));
        let open = &mut self.open[at];
        if let Some(tab) = open.tabs.get_mut(key)
            && tab.text == text
        {
            // Another window has saved these kept edits. The tab follows that, which
            // nobody can see: sooner or later it is as if it had read the file.
            let is_kept = tab.from.as_ref().is_some_and(|kept| kept.text == text);
            if is_kept && self.files[&key.1] == text {
                (tab.base, tab.from) = (text, None);
                open.written_again.insert(key.1.clone());
            }
            return true;
        }
        let old = self.open[at].tabs.get(key);
        if let Some(tab) = old
            && tab.state() != State::Same
        {
            self.fail(&format!("{:?} is gone, there is {text:?}", tab.text));
        }
        let may = old.map_or_else(|| vec![State::Same], |tab| tab.may.clone());
        let is_it = |kept: &&Kept| kept.at == *key && kept.text == text;
        let kept = self.kept.iter().chain(&self.ended).find(is_it).cloned();
        let is_file = self.files[&key.1] == text;
        if kept.is_none() && !self.texts[&key.1].contains(&text) {
            self.fail(&format!("nobody wrote {text:?}"));
        }
        if is_file && kept.is_some() {
            // The window can have loaded these edits before another one has saved them.
            self.open[at].written_again.insert(key.1.clone());
        }
        let kept = kept.filter(|_| !is_file);
        let base = kept.as_ref().map_or(&text, |kept| &kept.base).clone();
        let mut tab = Tab {
            text: String::new(),
            base,
            from: kept,
            may,
        };
        tab.has_now(text);
        self.open[at].tabs.insert(key.clone(), tab);
        true
    }

    fn now_has(&mut self, at: usize, key: &Key, text: String) {
        self.log(format!("now {text:?}"));
        let texts = self.texts.get_mut(&key.1).unwrap();
        texts.insert(text.clone());
        self.open[at].tabs.get_mut(key).unwrap().has_now(text);
    }

    fn edit(&mut self, at: usize) {
        let Some(key) = self.show(at) else { return };
        let typed = format!("{} ", self.number());
        let window = &mut self.open[at].window;
        window.command(Command::Move(Movement::Start, false));
        window.act(Action::Insert(typed.clone()));
        let text = contents(&mut window.local);
        let before = &self.open[at].tabs[&key].text;
        if text != *before {
            assert_eq!(text, typed + before);
            self.now_has(at, &key, text);
        }
    }

    fn undo(&mut self, at: usize) {
        let Some(key) = self.show(at) else { return };
        let is_undo = self.random(3) > 0;
        self.log(format!("undo: {is_undo}"));
        let command = if is_undo {
            Command::Undo
        } else {
            Command::Redo
        };
        let window = &mut self.open[at].window;
        window.command(command);
        let text = contents(&mut window.local);
        if !self.texts[&key.1].contains(&text) {
            self.fail(&format!("nobody wrote {text:?}"));
        }
        self.now_has(at, &key, text);
    }

    /// Hold the files against the model. This window may have saved some.
    #[track_caller]
    fn files(&mut self, at: Option<usize>) {
        for (name, had) in self.files.clone() {
            let text = fs::read_to_string(self.path(&name)).unwrap();
            let inode = fs::metadata(self.path(&name)).unwrap().ino();
            let is_new = self.inodes.insert(name.clone(), inode) != Some(inode);
            if text == had {
                if is_new {
                    for open in &mut self.open {
                        open.written_again.insert(name.clone());
                    }
                }
                continue;
            }
            self.log(format!("{name} has {text:?} now"));
            // It can have had this text before, when some tab read it.
            for open in &mut self.open {
                let has_read = |(key, tab): (&Key, &Tab)| key.1 == name && tab.base == text;
                if open.tabs.iter().any(has_read) {
                    open.written_again.insert(name.clone());
                }
            }
            let is_it = |(key, tab): &(&Key, &Tab)| key.1 == name && tab.text == text;
            // Two of its tabs can have this text, and one of them was allowed to save it.
            let tabs = at.map(|at| self.open[at].tabs.iter().filter(is_it));
            let tabs = tabs.and_then(|tabs| tabs.max_by_key(|(_, tab)| tab.base == had));
            let tab = tabs.map(|(key, tab)| (key.clone(), tab.base.clone()));
            // A tab that was not shown has the kept edits.
            let mut kept = self.kept.iter();
            let kept = kept.find(|kept| at.is_some() && kept.at.1 == name && kept.text == text);
            let base = match (&tab, kept) {
                (Some((_, base)), _) => base,
                (None, Some(kept)) => &kept.base,
                (None, None) => self.fail(&format!("{name} was written by nobody")),
            };
            if *base != had {
                self.fail(&format!("{had:?} was overwritten"));
            }
            match tab {
                Some((key, _)) => self.is_saved(at.unwrap(), &key),
                None => self.end(|kept| kept.at.1 == name && kept.text == text),
            }
            self.files.insert(name, text);
        }
    }

    fn is_saved(&mut self, at: usize, key: &Key) {
        let tab = self.open[at].tabs.get_mut(key).unwrap();
        tab.base = tab.text.clone();
        tab.may = vec![State::Same];
        if let Some(kept) = tab.from.take() {
            self.end(|other| other.number == kept.number);
        }
    }

    /// These kept edits are no more.
    fn end(&mut self, is_ended: impl Fn(&Kept) -> bool) {
        let ended = self.kept.extract_if(.., |kept| is_ended(kept));
        self.ended.extend(ended);
    }

    fn save(&mut self, at: usize) {
        let Some(key) = self.show(at) else { return };
        let tab = self.open[at].tabs[&key].clone();
        let had = self.files[&key.1].clone();
        let result = self.open[at].window.save();
        let told = self.open[at].window.message().to_owned();
        self.log(format!("save: {result:?}, {told}"));
        self.files(Some(at));
        match result {
            SaveResult::Saved => {
                let is_there = self.files[&key.1] == tab.text;
                let is_unsaved = tab.state() != State::Same;
                if is_unsaved && !is_there {
                    self.fail("not saved");
                }
                if is_there {
                    self.is_saved(at, &key);
                }
            }
            // Another window has closed it.
            SaveResult::Failed if tab.state() == State::Same => {}
            _ if tab.base == had && !self.open[at].written_again.contains(&key.1) => {
                self.fail("not saved")
            }
            _ => self.open[at].window.act(Action::CancelGuard),
        }
    }

    fn back_up(&mut self, at: usize) {
        self.log(format!("window {} backs up", self.open[at].number));
        let open = &mut self.open[at];
        open.window.back_up();
        for tab in open.tabs.values_mut() {
            tab.may.drain(..tab.may.len() - 1);
        }
    }

    /// Another program writes the file.
    fn change_outside(&mut self) {
        let names: Vec<_> = self.files.keys().cloned().collect();
        let name = self.one_of(&names).unwrap();
        let text = format!("{} theirs", self.number());
        self.log(format!("{name} is {text:?} now"));
        self.write(&name, text);
    }

    fn poll(&mut self, at: usize, most: usize) {
        for _ in 0..self.random(most) {
            self.open[at].window.step_unheard();
        }
    }

    /// For a while the backup does not work.
    fn fail_for_a_while(&mut self, at: usize) {
        let points = [
            (true, IoPoint::BackupWrite),
            (true, IoPoint::BackupSync),
            (true, IoPoint::BackupNames),
            (true, IoPoint::BackupRemoval),
            (true, IoPoint::JournalWrite),
            (true, IoPoint::JournalSync),
            (false, IoPoint::BackupFiles),
        ];
        let (is_profile, point) = self.one_of(&points).unwrap();
        self.log(format!("{point:?} fails"));
        let window = &self.open[at].window;
        let disk = match is_profile {
            true => window.profile.clone(),
            false => window.files.clone(),
        };
        disk.fail(point);
        self.edit(at);
        self.poll(at, 60);
        disk.fail(None);
        self.log(format!("{point:?} works"));
    }

    fn new_session(&mut self, at: usize) {
        let label = format!("Session {}", self.number());
        self.log(format!("new {label}"));
        self.open[at].window.act(Action::NewSession(label));
        self.open_file(at);
    }

    fn open_file(&mut self, at: usize) {
        let labels = self.open[at].window.labels();
        let names = self.files.keys().filter(|name| !labels.contains(name));
        let names: Vec<_> = names.cloned().collect();
        if let Some(name) = self.one_of(&names) {
            self.log(format!("open {name}"));
            let path = self.path(&name);
            let window = &mut self.open[at].window;
            let opened = window.local.open_and_switch(&path);
            window.settle();
            let number = self.open[at].number;
            self.log(format!("window {number}: {opened:?}"));
        }
    }

    /// Rename a file in the folder of the session.
    fn rename(&mut self, at: usize) {
        let names: Vec<_> = self.files.keys().cloned().collect();
        let old = self.one_of(&names).unwrap();
        let new = format!("{}{}", &old[..1], self.number());
        self.log(format!("rename {old} to {new}"));
        let kind = EntryKind::Rename {
            from: self.path(&old),
            name: (&new).into(),
        };
        let folder = fs::canonicalize(self.place.path("files")).unwrap();
        let window = &mut self.open[at].window;
        window.inbox.try_iter().for_each(drop);
        window.act(Action::FolderEntry(EntryRequest {
            id: 7,
            kind,
            server: None,
            location: Some(folder),
        }));
        let answer = window.inbox.try_iter().find_map(|event| match event {
            Event::FolderEntry(7, answer) => Some(answer),
            _ => None,
        });
        self.log(format!("{answer:?}"));
        if !answer.unwrap().is_ok() {
            return;
        }
        let renamed = |key: &Key| match key.1 == old {
            true => (key.0, new.clone()),
            false => key.clone(),
        };
        let content = self.files.remove(&old).unwrap();
        self.files.insert(new.clone(), content);
        let texts = self.texts.remove(&old).unwrap();
        self.texts.insert(new.clone(), texts);
        let inode = self.inodes.remove(&old).unwrap();
        self.inodes.insert(new.clone(), inode);
        for kept in self.kept.iter_mut().chain(&mut self.ended) {
            kept.at = renamed(&kept.at);
        }
        for open in &mut self.open {
            open.tabs = open
                .tabs
                .drain()
                .map(|(key, tab)| (renamed(&key), tab))
                .collect();
            if open.written_again.remove(&old) {
                open.written_again.insert(new.clone());
            }
        }
    }

    /// Move a tab to another session.
    fn move_tab(&mut self, at: usize) {
        let Some(key) = self.show(at) else { return };
        let shared = self.open[at].window.local.shared.as_ref().unwrap();
        let sessions = shared.profile().call(|registry| registry.page(None));
        let sessions: Vec<_> = sessions
            .unwrap()
            .iter()
            .map(|session| (session.id, session.membership))
            .collect();
        let destination = self.one_of(&sessions).unwrap();
        let source = sessions.iter().find(|session| session.0 == key.0);
        // Another window can have closed the session.
        let Some(source) = source.filter(|source| source.0 != destination.0) else {
            return;
        };
        self.log(format!("move {} to {destination:?}", key.1));
        let gate = Arc::default();
        let window = &mut self.open[at].window;
        window.inbox.try_iter().for_each(drop);
        let request = Action::MoveTabs(MoveRequest {
            source: *source,
            destination,
            tabs: vec![window.tab(&key.1)],
            group: None,
            gate: Arc::clone(&gate),
        });
        if let Err(error) = window.local.action(request) {
            return self.log(format!("not moved: {error}"));
        }
        let deadline = crate::test_support::deadline();
        let moved = loop {
            let mut events = window.inbox.try_iter();
            let moved = events.find_map(|event| match event {
                Event::Moved(of, result) if Arc::ptr_eq(&of, &gate) => Some(result),
                _ => None,
            });
            if let Some(moved) = moved {
                break moved;
            }
            assert!(Instant::now() < deadline, "not moved");
            window.step_unheard();
        };
        self.log(format!("moved: {moved:?}"));
        if moved.is_err() {
            return;
        }
        let there = (destination.0, key.1.clone());
        for kept in self.kept.iter_mut().chain(&mut self.ended) {
            if kept.at == key {
                kept.at = there.clone();
            }
        }
        for open in &mut self.open {
            if let Some(tab) = open.tabs.remove(&key) {
                open.tabs.insert(there.clone(), tab);
            }
        }
    }

    /// What the user says about this tab.
    fn answer_for(&mut self, at: usize, key: &Key) -> Option<Answer> {
        let answer = match self.random(7) {
            0 => None,
            1..=3 => Some(Save),
            _ => Some(Discard),
        };
        let number = self.open[at].number;
        let session = self.label(at, key.0);
        self.log(format!(
            "window {number}: {answer:?} for {} of {session}",
            key.1
        ));
        answer
    }

    /// The tab that a question is about. The window can still have the name and the
    /// session from before another one has changed them.
    fn key_of(&self, at: usize, after: After) -> Key {
        let window = &self.open[at].window;
        let shown = window.local.tab.screen.tab;
        let tab = after.target().or(shown).unwrap();
        let known = window.local.tabs.with_id(tab).unwrap();
        let row = window.local.file_row(tab).unwrap();
        let shared = window.local.shared.as_ref().unwrap();
        let look = move |registry: &mut Registry| registry.departed(&[], &[row]);
        let (_, rows) = shared.profile().call(look).unwrap();
        match rows.first().map(|row| (row.session, &row.kind)) {
            Some((session, TabKind::Named { path, .. })) => {
                let name = path.file_name().unwrap().to_string_lossy();
                (session, name.into_owned())
            }
            _ => (known.scope.unwrap(), known.label.to_string()),
        }
    }

    /// Answer the questions about one tab. Returns what comes then, or nothing if the
    /// user does not go on.
    fn answer(&mut self, at: usize, said: Said, discarded: &mut Vec<Key>) -> Option<Said> {
        let mut said = said;
        let mut chosen = None;
        loop {
            let (after, is_kept) = match said {
                Said::Asks(after) => (after, false),
                Said::AsksAboutKept(after) => (after, true),
                Said::Fails(_) | Said::AsksAgain(_) => {
                    self.log(format!("{said:?}"));
                    return None;
                }
                said => return Some(said),
            };
            let key = self.key_of(at, after);
            let answer = match chosen {
                Some(answer) => answer,
                None => self.answer_for(at, &key)?,
            };
            chosen = Some(answer);
            // The question shows the tab, which can have got another text meanwhile.
            if !is_kept && self.open[at].window.local.tab.screen.tab == after.target() {
                self.open[at].window.settle();
                self.look(at, &key);
            }
            let action = match (answer, is_kept) {
                (Discard, false) => Action::Discard(after, None),
                (Discard, true) => Action::DiscardKept(after),
                (Save, false) => Action::SaveGuard(after, None),
                (Save, true) => return None,
            };
            if answer == Discard {
                if is_kept {
                    self.kept_too.push(key.clone());
                }
                discarded.push(key);
            }
            said = self.open[at].window.ask(action);
            self.files(Some(at));
        }
    }

    fn close(&mut self, at: usize) {
        let Some(key) = self.show(at) else { return };
        self.log(format!("close {}", key.1));
        let window = &mut self.open[at].window;
        let tab = window.tab(&key.1);
        let said = window.ask(Action::Guard(After::Close(tab)));
        let mut discarded = Vec::new();
        let said = self.answer(at, said, &mut discarded);
        if !matches!(said, Some(Said::GoesOn(_))) {
            self.open[at].window.act(Action::CancelGuard);
            return;
        }
        let window = &mut self.open[at].window;
        window.inbox.try_iter().for_each(drop);
        window.act(Action::RemoveTab(tab));
        let deadline = crate::test_support::deadline();
        while self.open[at].window.local.tabs.with_id(tab).is_some() {
            let window = &mut self.open[at].window;
            if Instant::now() > deadline {
                let told = window.message().to_owned();
                self.fail(&format!("not closed: {told}"));
            }
            window.step_unheard();
            for event in window.inbox.try_iter() {
                if let Event::AskAgain(_)
                | Event::RemoveFailed(..)
                | Event::RemoveKept { .. }
                | Event::Failure(_) = event
                {
                    self.log.push("not closed".into());
                    window.act(Action::CancelGuard);
                    return;
                }
            }
        }
        self.log("closed");
        self.is_closed(at, &key);
    }

    /// The tab was closed by this window.
    fn is_closed(&mut self, at: usize, key: &Key) {
        if let Some(tab) = self.open[at].tabs.remove(key) {
            self.log(format!("without {:?}", tab.text));
        }
        self.end(|kept| kept.at == *key);
    }

    fn close_session(&mut self, at: usize) {
        if self.sessions(at).len() < 3 {
            return;
        }
        let Some(session) = self.select(at) else {
            return;
        };
        self.log("close the session");
        let window = &mut self.open[at].window;
        let said = window.ask(Action::CloseSession(CloseCommand::Survey(session)));
        let Said::Survey(summary) = said else {
            return self.log(format!("{said:?}"));
        };
        let plan = summary.plan;
        let choice = CloseCommand::Choose(plan, CloseChoice::Close);
        let mut said = window.ask(Action::CloseSession(choice));
        let mut discarded = Vec::new();
        loop {
            said = match said {
                Said::GoesOn(_) => {
                    let step = Action::CloseSession(CloseCommand::Step(plan));
                    self.open[at].window.ask(step)
                }
                Said::Closed(_) => break,
                said => match self.answer(at, said, &mut discarded) {
                    Some(said) => said,
                    None => {
                        self.log("the session stays");
                        self.open[at].window.act(Action::CancelGuard);
                        return;
                    }
                },
            };
        }
        self.log("the session is closed");
        let mut tabs: Vec<_> = self.open[at].tabs.keys().cloned().collect();
        tabs.retain(|key| key.0 == session);
        for key in tabs {
            self.is_closed(at, &key);
        }
        self.end(|kept| kept.at.0 == session);
    }

    fn quit(&mut self, at: usize) {
        self.log(format!("window {} quits", self.open[at].number));
        self.kept_too.clear();
        let mut said = self.open[at].window.ask(Action::Guard(After::Quit));
        let mut waiting = VecDeque::new();
        let mut discarded = Vec::new();
        loop {
            said = match said {
                Said::Tabs(tabs) => {
                    waiting = tabs.into();
                    Said::GoesOn(After::Quit)
                }
                Said::GoesOn(_) => {
                    let next = match waiting.pop_front() {
                        Some(tab) => Action::Guard(After::QuitTab(tab)),
                        None => Action::FinishQuit,
                    };
                    self.open[at].window.ask(next)
                }
                Said::Ready => break,
                said => match self.answer(at, said, &mut discarded) {
                    Some(said) => said,
                    None => {
                        self.log("it goes on");
                        self.open[at].window.act(Action::CancelGuard);
                        return;
                    }
                },
            };
        }
        self.log("it has quit");
        let open = self.open.remove(at);
        for (key, tab) in &open.tabs {
            if tab.state() != State::Same && !discarded.contains(key) {
                self.fail(&format!("{:?} is lost", tab.text));
            }
        }
        // Kept edits that another window has left meanwhile stay, unless the user was
        // asked about them.
        let kept_too = std::mem::take(&mut self.kept_too);
        self.end(|kept| kept_too.contains(&kept.at));
        for key in discarded {
            let tab = open.tabs.get(&key);
            let had = tab.and_then(|tab| tab.from.as_ref().map(|from| from.number));
            let is_known = tab.is_some_and(|tab| had.is_some() || tab.state() != State::Same);
            self.end(|kept| Some(kept.number) == had);
            for kept in &mut self.kept {
                kept.may_have_ended |= kept.at == key && !is_known;
            }
        }
        open.window.local.close();
    }

    fn kill(&mut self, at: usize) {
        self.log(format!("window {} is killed", self.open[at].number));
        let open = self.open.remove(at);
        open.window.kill();
        self.dead.extend(open.tabs);
    }

    /// A kill in the middle of a save.
    fn kill_in_save(&mut self, at: usize) {
        let Some(key) = self.show(at) else { return };
        self.open[at].window.act(Action::Save(None));
        self.poll(at, 12);
        self.log(format!("killed while {} is saved", key.1));
        // The save can be between its last look at the disk and the new file.
        for disk in [&self.open[at].window.profile, &self.open[at].window.files] {
            disk.set(|state| state.is_dead = true);
        }
        thread::sleep(Duration::from_millis(20));
        let tab = &self.open[at].tabs[&key];
        if let Some(from) = tab.from.as_ref() {
            let is_undone = tab.text == tab.base;
            let mut kept = self.kept.iter_mut();
            if let Some(kept) = kept.find(|kept| kept.number == from.number) {
                kept.may_have_ended |= is_undone;
                kept.may_stay = true;
            }
        }
        self.files(Some(at));
        self.kill(at);
    }

    /// Start once more after some windows were killed, and hold what the profile has
    /// against what may be left of them.
    fn after_crash(&mut self) {
        self.files(None);
        let mut looker = self.place.start(&[]);
        let mut found: Vec<(Key, String, String)> = Vec::new();
        for (name, content) in &self.files {
            let shared = looker.local.shared.as_ref().unwrap();
            let sought = Sought::Files(None, vec![self.path(name)]);
            let look = move |registry: &mut Registry| registry.with_edits(&sought);
            for with in shared.profile().call(look).unwrap() {
                looker.act(Action::SelectSession(with.session));
                looker.settle();
                let text = looker.text(name);
                let is_unsaved = looker.is_modified(name);

                self.log.push(format!(
                    "there is {text:?} in {name} of {}, unsaved: {is_unsaved}",
                    with.label
                ));
                assert_eq!(is_unsaved, text != *content);
                if is_unsaved {
                    found.push(((with.session, name.clone()), text, with.label));
                }
            }
        }
        if self.random(2) == 0 && looker.quit_with(&[]).is_none() {
            looker.local.close();
        } else {
            looker.kill();
        }
        let mut texts = HashSet::new();
        for (key, text, _) in &found {
            if !texts.insert((&key.1, text)) {
                self.fail(&format!("{text:?} is there twice"));
            }
        }

        // What became of the text of each tab.
        let mut kept = Vec::new();
        let mut ended = HashSet::new();
        for ((session, name), tab) in std::mem::take(&mut self.dead) {
            let is_of_it = |text: &String| tab.may.contains(&State::Text(text.clone()));
            let there: Vec<_> = found
                .iter()
                .filter(|(key, text, _)| key.1 == name && is_of_it(text))
                .collect();
            let is_saved = is_of_it(&self.files[&name]);
            // Everything is typed at the start. When the user has undone the kept edits
            // before that, they are not in the text, and nobody has decided about them.
            let from = tab.from.as_ref();
            let has_them = |text: &str| from.is_some_and(|from| is_made_from(text, &from.text));
            let mut is_over = true;
            match there[..] {
                [] if is_saved => {
                    is_over = has_them(&self.files[&name]);
                    let number = from.map(|from| from.number);
                    for kept in &mut self.kept {
                        kept.may_have_ended |= !is_over && Some(kept.number) == number;
                    }
                }
                [] if tab.may.contains(&State::Same) => continue,
                [] => self.fail(&format!("one of {:?} is lost", tab.may)),
                [(key, text, label)] => {
                    if key.0 != session && !label.starts_with("Recovered edits") {
                        self.fail(&format!("{text:?} is in {label}"));
                    }
                    is_over = has_them(text);
                    kept.push((key.clone(), text.clone(), tab.base.clone()));
                }
                _ => self.fail(&format!("several are there: {there:?}")),
            }
            ended.extend(tab.from.filter(|_| is_over).map(|kept| kept.number));
        }
        for old in self.kept.clone() {
            let is_there = found
                .iter()
                .any(|(key, text, _)| *key == old.at && *text == old.text);
            let is_saved = self.files[&old.at.1] == old.text;
            let is_ended = ended.contains(&old.number);
            if is_there && is_ended && !old.may_stay {
                self.fail(&format!("{:?} is still there", old.text));
            }
            if !is_there && !is_ended && !is_saved && !old.may_have_ended {
                self.fail(&format!("{:?} is lost", old.text));
            }
            if !is_there {
                self.end(|kept| kept.number == old.number);
            }
        }
        for (at, text, _) in found {
            if self.kept.iter().any(|kept| kept.text == text) {
                continue;
            }
            let Some((_, _, base)) = kept.iter().find(|(key, new, _)| *key == at && *new == text)
            else {
                self.fail(&format!("{text:?} was decided"));
            };
            let number = self.number();
            self.kept.push(Kept {
                number,
                at,
                text,
                base: base.clone(),
                may_have_ended: false,
                may_stay: false,
            });
        }
        for at in 0..self.open.len() {
            self.open[at].window.wait();
        }
    }

    fn act(&mut self) {
        if self.open.is_empty() {
            self.start();
        }
        let at = self.random(self.open.len());
        match self.random(43) {
            0..=9 => self.edit(at),
            10..=13 => self.undo(at),
            14..=16 => self.save(at),
            17..=20 => self.back_up(at),
            21 => self.change_outside(),
            22 | 23 => self.fail_for_a_while(at),
            24 => self.new_session(at),
            25 | 26 => self.open_file(at),
            27 | 28 => self.close(at),
            29 => self.close_session(at),
            30 => self.quit(at),
            31 | 32 if self.open.len() < 3 => self.start(),
            33 => {
                self.kill_in_save(at);
                self.after_crash();
            }
            34 | 35 => {
                self.kill(at);
                while !self.open.is_empty() && self.random(2) == 0 {
                    let at = self.random(self.open.len());
                    self.kill(at);
                }
                self.after_crash();
            }
            36 => self.rename(at),
            37 | 38 => self.move_tab(at),
            _ => self.poll(at, 60),
        }
        self.files(None);
        if !self.open.is_empty() {
            let at = self.random(self.open.len());
            self.poll(at, 6);
        }
    }

    fn finish(&mut self) {
        while !self.open.is_empty() {
            self.kill(0);
        }
        self.after_crash();
    }
}

/// C22: whatever comes in between, every text that was backed up and not decided is
/// in exactly one tab after the next start, no text that was discarded or saved is
/// there, and no file has changed without a save.
#[test]
fn edits_in_random_orders() {
    let number = |name: &str| std::env::var(name).ok()?.parse::<u64>().ok();
    let first = number("EDE_FIRST_SEED").unwrap_or(1);
    for seed in first..first + number("EDE_SEEDS").unwrap_or(8) {
        eprintln!("seed {seed}");
        let mut play = Play::new(seed);
        for _ in 0..80 {
            play.act();
        }
        play.finish();
    }
}
