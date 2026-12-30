//! Save All in random orders of everything that can happen beside it.

use super::*;
use crate::command::{Command, Movement};
use std::collections::HashMap;

/// What is known about a file and its tab.
struct Model {
    session: usize,
    /// Every text that the tab had, the last one now.
    texts: Vec<String>,
    /// The file has this one of them or a later one, or had it before another
    /// program changed it.
    from: usize,
    /// Nobody asked for the texts from this one on to be saved.
    to: usize,
    /// What another program wrote. It is never replaced.
    theirs: Option<String>,
    is_closed: bool,
}

impl Model {
    fn text(&self) -> &str {
        self.texts.last().unwrap()
    }

    fn at(&self, text: &str) -> Option<usize> {
        self.texts.iter().position(|had| had == text)
    }
}

struct Play {
    desk: Desk,
    seed: u64,
    files: HashMap<String, Model>,
    names: Vec<String>,
    sessions: [crate::recovery::Id; 2],
    shown: usize,
    /// For each session whose Save All was asked for, which text each of its files
    /// had then.
    runs: [Option<HashMap<String, usize>>; 2],
    /// Files that the user gave up in this quit.
    given_up: HashSet<String>,
    sequence: u64,
    count: usize,
    log: Vec<String>,
}

/// How a question ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Ended {
    GoesOn,
    Stopped,
}

impl Play {
    fn new(seed: u64) -> Self {
        let mut desk = Desk::new();
        let home = desk.local.session_scope().unwrap();
        desk.act(Action::NewSession("Other".into()));
        let other = desk.local.session_scope().unwrap();
        // Some of the tabs are always asleep.
        desk.local.awake_limit = 3;
        let mut play = Self {
            desk,
            seed: seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1,
            files: HashMap::new(),
            names: Vec::new(),
            sessions: [home, other],
            shown: 1,
            runs: [None, None],
            given_up: HashSet::new(),
            sequence: 0,
            count: 0,
            log: Vec::new(),
        };
        for session in [1, 0] {
            play.select(session);
            for at in 0..4 {
                let name = format!("{session}-{at}");
                play.desk.open(&[&name]);
                play.names.push(name.clone());
                let file = Model {
                    session,
                    texts: vec![name.clone()],
                    from: 0,
                    to: 1,
                    theirs: None,
                    is_closed: false,
                };
                play.files.insert(name, file);
            }
        }
        play
    }

    fn random(&mut self, bound: usize) -> usize {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        (self.seed % bound as u64) as usize
    }

    fn select(&mut self, session: usize) {
        let id = self.sessions[session];
        self.desk.act(Action::SelectSession(id));
        self.shown = session;
    }

    /// An open file of the session on screen.
    fn some_file(&mut self) -> Option<String> {
        let is_open = |file: &Model| file.session == self.shown && !file.is_closed;
        let names = self.names.iter();
        let mut open: Vec<_> = names.filter(|name| is_open(&self.files[*name])).collect();
        let open: Vec<_> = open.drain(..).cloned().collect();
        let at = self.random(open.len().max(1));
        open.get(at).cloned()
    }

    fn file(&mut self, name: &str) -> &mut Model {
        self.files.get_mut(name).unwrap()
    }

    /// The save of this file is asked for: what it has now may be written.
    fn wants(&mut self, name: &str) {
        let file = self.file(name);
        file.to = file.texts.len();
    }

    fn wants_all(&mut self, session: usize) {
        let mut since = HashMap::new();
        for name in self.names.clone() {
            let file = &self.files[&name];
            if file.session == session && !file.is_closed && !self.given_up.contains(&name) {
                since.insert(name.clone(), file.texts.len() - 1);
                self.wants(&name);
            }
        }
        self.runs[session] = Some(since);
    }

    /// Nothing but what the disk has now may be there from now on.
    fn is_given_up(&mut self, name: &str) {
        let text = self.desk.read(name);
        let file = self.file(name);
        if let Some(at) = file.at(&text) {
            (file.from, file.to) = (at, at + 1);
        }
    }

    /// Hear what the window is told, and hold the disk against what may be there.
    /// Returns how the question about `asked` has ended, if it has, or whether it
    /// is to be asked.
    fn look(&mut self, asked: Option<TabId>) -> (Option<Ended>, bool) {
        let (mut ended, mut is_asked) = (None, false);
        for event in self.desk.inbox.try_iter().collect::<Vec<_>>() {
            match event {
                Event::SavedAll(guard, report) => {
                    self.reported(&report, guard.is_some());
                    if guard == Some(self.sequence) && asked.is_some() {
                        ended = Some(Ended::Stopped);
                    }
                }
                Event::Saved(tab, SaveResult::Conflict(_), _) if asked == Some(tab) => {
                    ended = Some(Ended::Stopped);
                }
                Event::Proceed(at, _) | Event::Guard(at, _, false) if at == self.sequence => {
                    ended = Some(Ended::GoesOn);
                }
                Event::Guard(at, _, true) if at == self.sequence => is_asked = true,
                _ => {}
            }
        }
        for session in 0..2 {
            let id = Some(self.sessions[session]);
            let mut runs = self.desk.local.save_all.iter();
            if !runs.any(|run| run.session == id)
                && let Some(since) = self.runs[session].take()
            {
                // It went on with the question.
                self.has_all(&since, &HashSet::new(), None);
            }
        }
        for name in self.names.clone() {
            let text = self.desk.read(&name);
            let log = &self.log;
            let file = self.files.get_mut(&name).unwrap();
            if let Some(theirs) = &file.theirs {
                assert_eq!(text, *theirs, "{name} was replaced\n{log:#?}");
                continue;
            }
            let at = file.at(&text);
            let is_allowed = at.is_some_and(|at| (file.from..file.to).contains(&at));
            let texts = &file.texts[file.from..];
            assert!(is_allowed, "{name}: {text:?} of {texts:?}\n{log:#?}");
            file.from = at.unwrap();
        }
        (ended, is_asked)
    }

    /// Everything that Save All was to save is in its file, or it is listed.
    fn reported(&mut self, report: &SaveAllReport, is_guard: bool) {
        self.log.push(format!("{report:?}"));
        let mut sessions = self.sessions.iter();
        let session = sessions.position(|id| Some(*id) == report.session);
        let since = self.runs[session.unwrap()].take().expect("nobody asked");
        let listed: HashSet<_> = report.left.iter().map(|left| &*left.label).collect();
        for name in &listed {
            assert!(self.files[*name].theirs.is_some(), "{name} is listed");
        }
        assert!(!is_guard || !listed.is_empty());
        self.has_all(&since, &listed, report.stopped);
    }

    /// Which text was the last one in the file.
    fn saved(&self, name: &str) -> usize {
        let file = &self.files[name];
        let is_theirs = file.theirs.is_some();
        let at = file.at(&self.desk.read(name)).filter(|_| !is_theirs);
        at.unwrap_or(file.from)
    }

    fn has_all(
        &self,
        since: &HashMap<String, usize>,
        listed: &HashSet<&str>,
        stopped: Option<usize>,
    ) {
        let mut missing = 0;
        for (name, since) in since {
            let file = &self.files[name];
            let is_new = self.saved(name) >= *since;
            // Nothing was typed there, so there was nothing to save.
            let is_same = file.texts.len() == 1;
            if !is_new && !is_same && !listed.contains(&**name) && !file.is_closed {
                assert!(stopped.is_some(), "{name} is missing\n{:#?}", self.log);
                missing += 1;
            }
        }
        let stopped = stopped.unwrap_or(0);
        assert!(missing <= stopped, "{missing} missing\n{:#?}", self.log);
    }

    fn poll(&mut self, most: usize) {
        for _ in 0..self.random(most) {
            self.desk.step();
            self.look(None);
        }
    }

    fn edit(&mut self, name: &str) {
        self.count += 1;
        let text = format!("{} ", self.count);
        self.log.push(format!("edit {name}: {text}"));
        let start = Command::Move(Movement::Start, false);
        self.desk.local.switch_tab(self.desk.tab(name)).unwrap();
        self.desk.act(Action::Command(start));
        self.desk.act(Action::Insert(text.clone()));
        // A save that waits for others takes the text of the time when it begins.
        let is_queued = self.desk.local.queued_for(self.desk.tab(name));
        let is_running = is_queued || self.runs[self.shown].is_some();
        let file = self.file(name);
        file.texts.push(text + file.text());
        // Its turn can still come.
        if is_running {
            file.to = file.texts.len();
        }
    }

    fn change_outside(&mut self, name: &str) {
        // The save that runs can have looked at the file already.
        if self.desk.local.saving.is_some() {
            return;
        }
        self.count += 1;
        let text = format!("theirs {}", self.count);
        self.log.push(format!("another program changes {name}"));
        fs::write(self.desk.path(name), &text).unwrap();
        self.file(name).theirs = Some(text);
    }

    fn cancel(&mut self) -> Ended {
        self.log.push("the question is canceled".into());
        self.desk.act(Action::CancelGuard);
        Ended::Stopped
    }

    /// Ask about a tab and answer as a user would.
    fn ask(&mut self, after: After, name: &str) -> Ended {
        self.sequence += 1;
        self.desk.local.active_sequence = self.sequence;
        self.log.push(format!("ask about {name}: {after:?}"));
        self.desk.act(Action::Guard(after));
        let deadline = crate::test_support::deadline();
        let mut choice = 0;
        loop {
            assert!(Instant::now() < deadline, "no answer\n{:#?}", self.log);
            match self.look(after.target()) {
                (Some(Ended::Stopped), _) => return self.cancel(),
                (Some(Ended::GoesOn), _) => {
                    self.log.push("it goes on".into());
                    if choice == 3 {
                        self.is_given_up(name);
                    }
                    return Ended::GoesOn;
                }
                (None, true) => {
                    choice = self.random(5);
                    if !self.answer(choice, after, name) {
                        return self.cancel();
                    }
                }
                (None, false) => {}
            }
            if self.random(80) == 0 {
                return self.cancel();
            }
            self.desk.step();
        }
    }

    fn answer(&mut self, choice: usize, after: After, name: &str) -> bool {
        match choice {
            0 | 1 if !matches!(after, After::Close(_)) => {
                self.log.push("answer Save All".into());
                self.wants_all(self.files[name].session);
                self.desk.act(Action::SaveAllGuard(after));
            }
            0..=2 => {
                self.log.push("answer Save".into());
                self.wants(name);
                self.desk.act(Action::SaveGuard(after, None));
            }
            3 => {
                self.log.push("answer Discard".into());
                self.given_up.insert(name.to_owned());
                for run in self.runs.iter_mut().flatten() {
                    run.remove(name);
                }
                self.desk.act(Action::Discard(after, None));
            }
            _ => return false,
        }
        true
    }

    fn quit(&mut self) {
        self.sequence += 1;
        self.desk.local.active_sequence = self.sequence;
        self.desk.act(Action::Guard(After::Quit));
        self.look(None);
        for name in self.names.clone() {
            if !self.files[&name].is_closed {
                let after = After::QuitTab(self.id(&name));
                if self.ask(after, &name) == Ended::Stopped {
                    return;
                }
            }
        }
        for name in &self.names {
            let file = &self.files[name];
            let is_decided = file.is_closed
                || file.texts.len() == 1
                || self.given_up.contains(name)
                || self.saved(name) + 1 == file.texts.len();
            assert!(is_decided, "{name} is lost\n{:#?}", self.log);
        }
        self.desk.act(Action::CancelGuard);
    }

    fn id(&self, name: &str) -> TabId {
        let mut tabs = self.desk.local.tabs.iter();
        tabs.find(|tab| &*tab.label == name).unwrap().id
    }

    fn close(&mut self, name: &str) {
        let id = self.id(name);
        if self.ask(After::Close(id), name) == Ended::GoesOn {
            self.desk.act(Action::RemoveTab(id));
            self.file(name).is_closed = true;
            self.is_given_up(name);
        }
    }

    fn act(&mut self) {
        let name = self.some_file();
        let rarely = self.random(3) == 0;
        match (self.random(20), name) {
            (0..=6, Some(name)) => self.edit(&name),
            (7..=9, _) => {
                self.log.push(format!("Save All in {}", self.shown));
                self.wants_all(self.shown);
                self.desk.act(Action::SaveAll);
            }
            (10, _) => {
                let shown = self.desk.local.tab.screen.tab;
                let shown = shown.and_then(|id| self.desk.local.tabs.with_id(id));
                let name = shown.map(|tab| tab.label.to_string());
                if let Some(name) = name.filter(|name| self.files.contains_key(name)) {
                    self.log.push(format!("Save {name}"));
                    self.wants(&name);
                    self.desk.act(Action::Save(None));
                }
            }
            (11, _) => {
                self.log.push("stop".into());
                self.desk.act(Action::StopSaveAll);
            }
            (12, Some(name)) if rarely => self.change_outside(&name),
            (13, Some(name)) if rarely => {
                self.close(&name);
                self.given_up.clear();
            }
            (14 | 15, _) => {
                self.quit();
                self.given_up.clear();
            }
            (16, _) => {
                self.log.push("the other session".into());
                self.select(1 - self.shown);
            }
            _ => self.poll(40),
        }
        self.poll(6);
    }

    /// Everything ends, and each text that is not in its file is in its tab.
    fn end(&mut self) {
        let deadline = crate::test_support::deadline();
        while !self.desk.local.save_all.is_empty() || self.desk.local.saving.is_some() {
            assert!(Instant::now() < deadline, "no end\n{:#?}", self.log);
            self.desk.step();
            self.look(None);
        }
        self.look(None);
        for name in self.names.clone() {
            let file = &self.files[&name];
            if file.is_closed {
                continue;
            }
            let expected = file.text().to_owned();
            let is_edited = file.texts.len() > 1;
            if self.shown != file.session {
                self.select(file.session);
            }
            self.desk.show(&name);
            assert_eq!(contents(&mut self.desk.local), expected, "{name}");
            if is_edited {
                let is_saved = self.saved(&name) + 1 == self.files[&name].texts.len();
                assert_eq!(self.desk.is_modified(&name), !is_saved, "{name}");
            }
        }
    }
}

/// C16: whatever comes in between, every file has a text that was to be saved,
/// what another program wrote is never replaced, a text that was given up is
/// never written, and what is not in its file is in its tab.
#[test]
fn save_all_in_random_orders() {
    let number = |name: &str| std::env::var(name).ok()?.parse::<u64>().ok();
    let first = number("EDE_FIRST_SEED").unwrap_or(1);
    for seed in first..first + number("EDE_SEEDS").unwrap_or(12) {
        eprintln!("seed {seed}");
        let mut play = Play::new(seed);
        for _ in 0..60 {
            play.act();
        }
        play.end();
    }
}
