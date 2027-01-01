//! Save All and Keep All in random orders, while the server goes and comes back.

use super::*;
use std::collections::{HashMap, HashSet};

/// What is known about a file and its tab.
struct Model {
    path: PathBuf,
    /// Every text that the tab had, the last one now.
    texts: Vec<String>,
    /// The file has this one of them or a later one.
    from: usize,
    /// Nobody asked for the texts from this one on to be saved.
    to: usize,
    /// What another program wrote. It is never replaced.
    theirs: Option<String>,
}

impl Model {
    fn at(&self, text: &str) -> Option<usize> {
        self.texts.iter().position(|had| had == text)
    }

    /// Which text the file has, or had before another program changed it.
    fn saved(&self) -> usize {
        let text = fs::read_to_string(&self.path).unwrap();
        let at = self.at(&text).filter(|_| self.theirs.is_none());
        at.unwrap_or(self.from)
    }
}

/// How a question ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Ended {
    GoesOn,
    Stopped,
}

struct Play {
    setup: Setup,
    window: Window,
    seed: u64,
    files: HashMap<&'static str, Model>,
    /// Which text each file had when Save All was asked for.
    run: Option<HashMap<&'static str, usize>>,
    /// Files that the user discarded in this quit, and those that are kept.
    given_up: HashSet<&'static str>,
    kept: HashSet<&'static str>,
    /// Keep All was the answer in this quit.
    keeps_all: bool,
    is_away: bool,
    /// Discard was the last answer.
    discards: bool,
    /// The save of the file in question may have reached the server or not, so it is
    /// asked about once more.
    uncertain: Option<JobId>,
    sequence: u64,
    count: usize,
    log: Vec<String>,
}

impl Window {
    fn name_of(&self, tab: TabId) -> Option<String> {
        let tab = self.local.tabs.with_id(tab);
        tab.map(|tab| tab.label.to_string())
    }
}

impl Play {
    fn new(setup: Setup, seed: u64) -> Self {
        let mut window = setup.window();
        // Some of the tabs are always asleep.
        window.local.awake_limit = 3;
        let mut files = HashMap::new();
        for name in FIVE {
            let path = setup.remote.write(name, name.as_bytes());
            window.open(&[&path]);
            let file = Model {
                path,
                texts: vec![name.into()],
                from: 0,
                to: 1,
                theirs: None,
            };
            files.insert(name, file);
        }
        Self {
            setup,
            window,
            seed: seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1,
            files,
            run: None,
            given_up: HashSet::new(),
            kept: HashSet::new(),
            keeps_all: false,
            is_away: false,
            discards: false,
            uncertain: None,
            sequence: 0,
            count: 0,
            log: Vec::new(),
        }
    }

    fn random(&mut self, bound: usize) -> usize {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        (self.seed % bound as u64) as usize
    }

    fn file(&mut self, name: &str) -> &mut Model {
        self.files.get_mut(name).unwrap()
    }

    fn wants(&mut self, name: &str) {
        let file = self.file(name);
        file.to = file.texts.len();
    }

    fn wants_all(&mut self) {
        let mut since = HashMap::new();
        for name in FIVE {
            if !self.given_up.contains(name) && !self.kept.contains(name) {
                since.insert(name, self.files[name].texts.len() - 1);
                self.wants(name);
            }
        }
        self.run = Some(since);
    }

    /// Nobody asks for the texts of this file any more.
    fn is_settled(&mut self, name: &'static str) {
        let file = self.file(name);
        let at = file.saved();
        (file.from, file.to) = (at, at + 1);
        self.is_left_out(name);
    }

    fn is_left_out(&mut self, name: &str) {
        if let Some(run) = &mut self.run {
            run.remove(name);
        }
    }

    /// The question is settled. Edits that are stored take the place of a save that
    /// waits, and so does Discard. An answer that was taken back does not.
    fn has_decided(&mut self, asked: Option<TabId>) {
        let Some(name) = asked.and_then(|tab| self.window.name_of(tab)) else {
            return;
        };
        let name = FIVE.into_iter().find(|own| *own == name).unwrap();
        if self.discards {
            self.given_up.insert(name);
            self.is_settled(name);
        }
        let is_stored = |text: &String| self.setup.stored_texts().contains(text);
        if self.files[name].texts.last().is_some_and(is_stored) {
            self.is_left_out(name);
        }
    }

    /// Hear what the window is told, and hold the files against what may be there.
    /// Returns how the question about `asked` has ended, if it has, or whether it
    /// is to be asked.
    fn look(&mut self, asked: Option<TabId>) -> (Option<Ended>, bool) {
        let (mut ended, mut is_asked) = (None, false);
        for event in self.window.inbox.try_iter().collect::<Vec<_>>() {
            match event {
                Event::SavedAll(guard, report) => {
                    self.reported(&report);
                    if guard == Some(self.sequence) && asked.is_some() {
                        ended = Some(Ended::Stopped);
                    }
                }
                Event::Saved(tab, SaveResult::Saved, _) if asked == Some(tab) => {}
                Event::Saved(tab, result, message) if asked == Some(tab) => {
                    self.log.push(format!("not saved: {result:?} {message:?}"));
                    ended = Some(Ended::Stopped);
                }
                Event::Proceed(at, _) | Event::Guard(at, _, false) if at == self.sequence => {
                    self.has_decided(asked);
                    ended = Some(Ended::GoesOn);
                }
                Event::GuardSaveStopped(at) if at == self.sequence => {
                    ended = Some(Ended::Stopped);
                }
                Event::Guard(at, _, true) if at == self.sequence => is_asked = true,
                Event::Uncertain(at, _, job) if at == self.sequence => {
                    self.uncertain = Some(job);
                    is_asked = true;
                }
                Event::NotKept(_, _, reason) => panic!("{reason}\n{:#?}", self.log),
                _ => {}
            }
        }
        if self.window.local.save_all.is_empty()
            && let Some(since) = self.run.take()
        {
            // It went on with the question.
            self.has_all(&since, &HashSet::new(), None);
        }
        for name in FIVE {
            let log = &self.log;
            let file = self.files.get_mut(name).unwrap();
            let text = fs::read_to_string(&file.path).unwrap();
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
    fn reported(&mut self, report: &SaveAllReport) {
        self.log.push(format!("{report:?}"));
        let since = self.run.take().expect("nobody asked");
        let listed: HashSet<_> = report.left.iter().map(|left| &*left.label).collect();
        for name in &listed {
            let is_theirs = self.files[*name].theirs.is_some();
            assert!(is_theirs, "{name} is listed\n{:#?}", self.log);
        }
        self.has_all(&since, &listed, report.stopped);
    }

    fn has_all(
        &self,
        since: &HashMap<&'static str, usize>,
        listed: &HashSet<&str>,
        stopped: Option<usize>,
    ) {
        let missing = since.iter().filter(|(name, since)| {
            let file = &self.files[**name];
            file.saved() < **since && !listed.contains(**name)
        });
        let missing = missing.count();
        let stopped = stopped.unwrap_or(0);
        assert!(missing <= stopped, "{missing} missing\n{:#?}", self.log);
    }

    fn step(&mut self) {
        self.window.local.poll_background();
        thread::sleep(Duration::from_millis(1));
    }

    fn poll(&mut self, most: usize) {
        for _ in 0..self.random(most) {
            self.step();
            self.look(None);
        }
    }

    fn edit(&mut self, name: &'static str) {
        self.count += 1;
        let text = format!("{} ", self.count);
        self.log.push(format!("edit {name}: {text}"));
        self.window.act(Action::Switch(self.window.tab(name)));
        let start = Command::Move(crate::command::Movement::Start, false);
        self.window.act(Action::Command(start));
        self.window.insert(&text);
        // A save that waits for others takes the text of the time when it begins,
        // and Save All that of the turn of a tab.
        let is_queued = self.window.local.queued_for(self.window.tab(name));
        let is_running = is_queued || self.run.is_some();
        let file = self.file(name);
        file.texts.push(text + file.texts.last().unwrap());
        if is_running {
            file.to = file.texts.len();
        }
    }

    fn change_outside(&mut self, name: &'static str) {
        // The save that runs can have looked at the file already.
        if self.window.local.saving.is_some() {
            return;
        }
        // A tab without edits shows the new text once it was asleep.
        let file = &self.files[name];
        if file.theirs.is_none() && file.saved() + 1 == file.texts.len() {
            return;
        }
        self.count += 1;
        let text = format!("theirs {}", self.count);
        self.log.push(format!("another program changes {name}"));
        let file = self.file(name);
        fs::write(&file.path, &text).unwrap();
        file.theirs = Some(text);
    }

    fn lose(&mut self) {
        if self.is_away {
            return;
        }
        self.is_away = true;
        if self.random(2) == 0 {
            self.log.push("the server goes".into());
            self.setup.remote.server.go();
        } else {
            // Before the server has the text, or after that.
            let at = [
                Step::Swap,
                Step::Confirm,
                Step::Confirm,
                Step::Arrived,
                Step::LookAgain,
                Step::Same,
            ][self.random(6)];
            self.log
                .push(format!("the connection is cut in the next save: {at:?}"));
            let save = self.random(3) + 1;
            self.window.cut_at_step(save, at);
            self.setup_goes_when_cut();
        }
    }

    /// Have some files saved until the connection is cut, which can take none.
    fn setup_goes_when_cut(&mut self) {
        self.log.push("Save All".into());
        self.wants_all();
        self.window.act(Action::SaveAll);
        while self.window.away().is_none() && !self.window.local.save_all.is_empty() {
            self.step();
            self.look(None);
        }
        self.setup.remote.server.go();
    }

    fn come_back(&mut self) {
        if !std::mem::take(&mut self.is_away) {
            return;
        }
        self.log.push("the server is back".into());
        // The client can still take the old connection for a good one.
        let until = deadline();
        while self.window.away().is_none() {
            assert!(Instant::now() < until, "not lost\n{:#?}", self.log);
            self.step();
            self.look(None);
        }
        self.window.come_back(&self.setup);
        self.look(None);
    }

    fn cancel(&mut self) -> Ended {
        self.log.push("the question is canceled".into());
        self.window.act(Action::CancelGuard);
        Ended::Stopped
    }

    /// Ask about a tab and answer as a user would.
    fn ask(&mut self, after: After, name: &'static str) -> Ended {
        self.sequence += 1;
        (self.discards, self.uncertain) = (false, None);
        self.window.local.active_sequence = self.sequence;
        self.log.push(format!("ask about {name}: {after:?}"));
        self.window.act(Action::Guard(after));
        let until = deadline();
        loop {
            assert!(Instant::now() < until, "no answer\n{:#?}", self.log);
            match self.look(after.target()) {
                (Some(Ended::Stopped), _) => return self.cancel(),
                (Some(Ended::GoesOn), _) => {
                    self.log.push("it goes on".into());
                    return Ended::GoesOn;
                }
                (None, true) if !self.answer(after, name) => return self.cancel(),
                (None, _) => {}
            }
            match self.random(300) {
                0 => {
                    // What is decided already counts.
                    self.look(after.target());
                    return self.cancel();
                }
                1 if !self.is_away => {
                    self.is_away = true;
                    self.log.push("the server goes".into());
                    self.setup.remote.server.go();
                }
                _ => {}
            }
            self.step();
        }
    }

    fn answer(&mut self, after: After, name: &'static str) -> bool {
        self.discards = false;
        if let Some(job) = self.uncertain.take() {
            if self.random(2) == 0 {
                return false;
            }
            self.log.push("answer Discard once more".into());
            self.discards = true;
            self.window.act(Action::Discard(after, Some(job)));
            return true;
        }
        // The buttons change with the connection, and a click can be too early.
        let quits = matches!(after, After::QuitTab(_));
        let keeps = quits && self.window.away().is_some() && self.random(10) > 0;
        match self.random(10) {
            0..=3 if keeps => {
                self.log.push("answer Keep All".into());
                self.keeps_all = true;
                self.window.act(Action::KeepAllEdits(after));
            }
            0..=3 => {
                self.log.push("answer Save All".into());
                self.keeps_all = false;
                self.wants_all();
                self.window.act(Action::SaveAllGuard(after));
            }
            4..=6 if keeps => {
                self.log.push("answer Keep Edits".into());
                self.window.act(Action::KeepEdits(after));
            }
            4..=6 => {
                self.log.push("answer Save".into());
                self.wants(name);
                self.window.act(Action::SaveGuard(after, None));
            }
            7 | 8 => {
                self.log.push("answer Discard".into());
                self.discards = true;
                self.window.act(Action::Discard(after, None));
                // A save that runs ends first.
                while self.window.local.saving.is_some() {
                    self.step();
                }
            }
            _ => return false,
        }
        true
    }

    fn quit(&mut self) {
        self.sequence += 1;
        self.window.local.active_sequence = self.sequence;
        self.window.act(Action::Guard(After::Quit));
        self.look(None);
        for name in FIVE {
            let after = After::QuitTab(self.window.tab(name));
            if self.ask(after, name) == Ended::Stopped {
                return;
            }
            let stored = self.setup.stored_texts();
            if stored.contains(self.files[name].texts.last().unwrap()) {
                self.kept.insert(name);
            }
        }
        let stored = self.setup.stored_texts();
        for name in FIVE {
            let file = &self.files[name];
            let is_decided = self.given_up.contains(name)
                || file.saved() + 1 == file.texts.len()
                || stored.contains(file.texts.last().unwrap());
            assert!(is_decided, "{name} is lost\n{:#?}", self.log);
        }
        self.window.act(Action::CancelGuard);
    }

    fn act(&mut self) {
        let name = FIVE[self.random(FIVE.len())];
        match self.random(20) {
            0..=5 => self.edit(name),
            6..=8 => {
                self.log.push("Save All".into());
                self.wants_all();
                self.window.act(Action::SaveAll);
            }
            9 => {
                self.log.push(format!("Save {name}"));
                self.window.act(Action::Switch(self.window.tab(name)));
                self.wants(name);
                self.window.act(Action::Save(None));
            }
            10 => {
                self.log.push("stop".into());
                self.window.act(Action::StopSaveAll);
            }
            11 if self.random(4) == 0 => self.change_outside(name),
            12 | 13 => self.lose(),
            14 | 15 => self.come_back(),
            16 | 17 => {
                self.quit();
                self.given_up.clear();
                self.kept.clear();
                self.keeps_all = false;
            }
            18 => {
                let after = After::CloseSession(self.window.tab(name));
                self.ask(after, name);
                self.window.act(Action::CancelGuard);
                self.given_up.clear();
                self.kept.clear();
            }
            _ => self.poll(60),
        }
        self.poll(6);
    }

    /// With the server back, everything can be saved, and each text that is not in
    /// its file is in its tab.
    fn end(mut self) {
        self.come_back();
        self.log.push("the last Save All".into());
        self.wants_all();
        self.window.act(Action::SaveAll);
        let until = deadline();
        let is_busy = |local: &Coordinator| {
            !local.save_all.is_empty() || local.saving.is_some() || !local.saves.is_empty()
        };
        while is_busy(&self.window.local) {
            assert!(Instant::now() < until, "no end\n{:#?}", self.log);
            self.step();
            self.look(None);
        }
        self.look(None);
        let stored = self.setup.stored_texts();
        for name in FIVE {
            self.window.act(Action::Switch(self.window.tab(name)));
            self.window.settled();
            let text = self.window.text();
            let file = &self.files[name];
            assert_eq!(text, *file.texts.last().unwrap(), "{name}");
            if file.theirs.is_none() {
                assert_eq!(fs::read_to_string(&file.path).unwrap(), text);
                let is_stored = stored.iter().any(|stored| stored.ends_with(name));
                assert!(!is_stored, "{name} is still kept\n{:#?}", self.log);
            }
        }
        self.window.close();
    }
}

/// C16: whatever comes in between, every file has a text that was to be saved,
/// what another program wrote is never replaced, a text that was given up is
/// never written, and what is not in its file is in its tab or kept.
#[test]
fn save_all_in_random_orders_with_drops() {
    let number = |name: &str| std::env::var(name).ok()?.parse::<u64>().ok();
    let first = number("EDE_FIRST_SEED").unwrap_or(1);
    for seed in first..first + number("EDE_SEEDS").unwrap_or(3) {
        eprintln!("seed {seed}");
        let Some(setup) = Setup::new() else { return };
        let mut play = Play::new(setup, seed);
        for _ in 0..50 {
            play.act();
        }
        play.end();
    }
}
