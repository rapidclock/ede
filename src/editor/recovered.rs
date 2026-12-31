//! What the user sees of the unsaved edits that an ede left which ended without a
//! Quit.
//!
//! The profile puts them on the rows of their tabs, at the start or while this
//! window runs, and tells which those were ([`Recovered`]). Here they are named in
//! the status row, and a start with the same file or folder as before shows the
//! session that has them.

use super::*;
use crate::{
    document::OpenKept,
    recovery::{
        Id,
        catalog::registry::{Recovered, RecoveredEdits, Registry, Sought, WithEdits},
    },
    stream::Startup,
    text::{grouped, safe},
};

/// How many sessions a text names.
const NAMED: usize = 3;

/// Edits of which the first belong to the tab on screen. They are told when it has
/// loaded, together with what became of its file.
pub(super) struct Untold {
    row: Id,
    edits: Vec<RecoveredEdits>,
}

/// Some of these names, and how many there are: `docs, site @ web1`, or `a, b, c and 4
/// more`.
fn named(mut names: Vec<String>) -> (usize, String) {
    names.sort_unstable();
    names.dedup();
    let more = names.len().saturating_sub(NAMED);
    let mut text = names[..names.len() - more].join(", ");
    if more != 0 {
        text += &format!(" and {} more", grouped(more as u64));
    }
    (names.len(), text)
}

/// The names of the sessions with these edits, and how many there are.
fn sessions<'a>(edits: impl Iterator<Item = &'a RecoveredEdits>) -> (usize, String) {
    named(edits.map(|edits| safe(&edits.label)).collect())
}

/// Whether some of them are to the same file, for which each has a tab of its own.
fn has_file_twice<'a>(edits: impl Iterator<Item = &'a RecoveredEdits>) -> bool {
    let mut files = HashSet::new();
    let mut edits = edits.map(|edits| (&edits.path, edits.server.as_ref().map(|it| &it.name)));
    !edits.all(|file| files.insert(file))
}

/// `to a.txt`, `to 3 files` or `in 3 tabs`
fn files(edits: &[RecoveredEdits]) -> String {
    let count = grouped(edits.len() as u64);
    match edits {
        [only] => format!("to {}", session::path_label(&only.path)),
        edits if has_file_twice(edits.iter()) => format!("in {count} tabs"),
        _ => format!("to {count} files"),
    }
}

/// Which edits are back in their tabs, for a window with the session `here` on
/// screen.
fn restored_text(edits: &[RecoveredEdits], here: Option<Id>) -> String {
    let your = if edits.len() == 1 { "your " } else { "" };
    let text = format!("Restored {your}unsaved edits {}", files(edits));
    text + &elsewhere_text(edits, here, edits.len())
}

/// The same when the tab on screen has the first of them, to the file with this name.
fn restored_here_text(name: &str, edits: &[RecoveredEdits], here: Option<Id>) -> String {
    let text = format!("Restored your unsaved edits to {name}");
    let others = &edits[1..];
    let more = grouped(others.len() as u64);
    let others_text = match (others.len(), has_file_twice(edits.iter())) {
        (0, _) => return text,
        (1, false) => " and 1 other file".to_owned(),
        (1, true) => " and those in 1 other tab".to_owned(),
        (_, false) => format!(" and {more} other files"),
        (_, true) => format!(" and those in {more} other tabs"),
    };
    text + &others_text + &elsewhere_text(others, here, edits.len())
}

/// Where those of `count` edits are that are not in the session `here`.
fn elsewhere_text(edits: &[RecoveredEdits], here: Option<Id>, count: usize) -> String {
    let elsewhere = || edits.iter().filter(|edits| Some(edits.session) != here);
    let number = elsewhere().count();
    let some = match number {
        0 => return String::new(),
        all if all == count => String::new(),
        1 => ", one of them".to_owned(),
        some => format!(", {} of them", grouped(some as u64)),
    };
    match sessions(elsewhere()) {
        (1, name) => format!("{some} in the session {name}"),
        (_, names) => format!("{some} in other sessions: {names}"),
    }
}

/// Where the edits are that had no place on the row of their own tab.
fn apart_text(edits: &[RecoveredEdits]) -> String {
    let files = files(edits);
    match sessions(edits.iter()) {
        (1, name) => format!("Other unsaved edits {files} are in the session {name}"),
        (_, names) => format!("Other unsaved edits {files} are in the sessions {names}"),
    }
}

/// Where unsaved edits are to files that the user has named.
fn mention_text(edits: &[&WithEdits]) -> Option<String> {
    let label = |edits: &&WithEdits| session::path_label(&edits.path).to_string();
    let (_, files) = named(edits.iter().map(label).collect());
    let labels = edits.iter().map(|edits| safe(&edits.label));
    match named(labels.collect()) {
        (0, _) => None,
        (1, name) => Some(format!(
            "Unsaved edits to {files} are in the session {name}"
        )),
        (_, names) => Some(format!(
            "Unsaved edits to {files} are in the sessions {names}"
        )),
    }
}

impl Coordinator {
    /// Tell the user which unsaved edits were found, if some were.
    /// Then comes `more`.
    pub(super) fn tell_recovered(&mut self, recovered: Recovered, more: Option<String>) {
        let (apart, mut edits): (Vec<_>, Vec<_>) = recovered
            .edits
            .into_iter()
            .partition(|edits| edits.is_apart);
        let mut texts = Vec::new();
        if let Some(untold) = self.untold.take() {
            edits.extend(untold.edits);
        }
        // Those of the tab on screen come first, and with them what became of its
        // file, as soon as it has them.
        let shown = self
            .tab
            .screen
            .tab
            .filter(|id| self.is_unconnected(*id).is_none());
        let shown = shown.and_then(|id| self.file_row(id));
        if let Some(place) = edits.iter().position(|edits| Some(edits.tab) == shown) {
            edits.swap(0, place);
            self.untold = Some(Untold {
                row: edits[0].tab,
                edits,
            });
            self.tell_with_loaded();
        } else if !edits.is_empty() {
            texts.push(restored_text(&edits, self.session_scope()));
        }
        if !apart.is_empty() {
            texts.push(apart_text(&apart));
        }
        for damaged in recovered.damaged {
            let advice = if damaged.is_needed {
                ". Do not delete it: other unsaved edits are still there"
            } else {
                ", which you can delete"
            };
            texts.push(format!(
                "Some unsaved edits of an ede that ended could not be read. They were left in \
                 {}{advice}",
                safe(&damaged.folder.to_string_lossy())
            ));
        }
        if let Some(reason) = recovered.failure {
            texts.push(format!(
                "Unsaved edits of an ede that ended could not be taken over: {}. ede tries again",
                safe(reason.trim_end_matches('.'))
            ));
        }
        texts.extend(more);
        self.notice(texts);
    }

    fn notice(&mut self, texts: Vec<String>) {
        match texts.as_slice() {
            [] => {}
            [text] => self.event(Event::Notice(text.clone())),
            texts => self.event(Event::Notice(texts.join(". ") + ".")),
        }
    }

    /// The tab on screen can have its edits already, and has said so without the
    /// others.
    fn tell_with_loaded(&mut self) {
        let Some(id) = self.tab.screen.tab else {
            return;
        };
        let Some(tab) = self.tabs.with_id(id) else {
            return;
        };
        let is_there = !self.tab.screen.loading
            && !self.settling(id)
            && !self.following.contains(&id)
            && !self.awaits_kept(id);
        if !is_there {
            return;
        }
        let label = tab.label.clone();
        let alone = kept::restored_alone(&label, tab.server.as_deref());
        let rest = self.tab.screen.message.strip_prefix(&alone);
        match rest.map(str::to_owned) {
            Some(rest) => {
                if let Some(all) = self.restored_with_others(id, &label) {
                    self.tab.screen.report_news(all + &rest);
                }
            }
            None => self.tell_without(id, self.has_other_kept(id)),
        }
    }

    /// Tab `id` has its unsaved edits back: the first sentence of what it says about
    /// that, with the others that came with them.
    pub(super) fn restored_with_others(&mut self, id: TabId, name: &str) -> Option<String> {
        let row = self.file_row(id)?;
        let untold = self.untold.take_if(|untold| untold.row == row)?;
        Some(restored_here_text(
            name,
            &untold.edits,
            self.session_scope(),
        ))
    }

    /// Tab `id` does not get its edits now. `is_kept`: they stay on its row, because
    /// it has other changes. The others are told all the same.
    pub(super) fn tell_without(&mut self, id: TabId, is_kept: bool) {
        let row = self.file_row(id);
        let Some(untold) = self.untold.take_if(|untold| Some(untold.row) == row) else {
            return;
        };
        let mut texts = Vec::new();
        if is_kept {
            texts.push(format!(
                "Other unsaved edits {} are kept with its Tab. Closing it asks about them",
                files(&untold.edits[..1])
            ));
        }
        if untold.edits.len() > 1 {
            texts.push(restored_text(&untold.edits[1..], self.session_scope()));
        }
        self.notice(texts);
    }

    /// Attach the first session of this window. Returns the sessions with unsaved
    /// edits to what the user has named, which this is not one of.
    ///
    /// After a crash the same command as before is to show what the user had, and
    /// not the old text beside it. So a file or folder of this computer goes to the
    /// session with unsaved edits to it, if those come from a crash.
    pub(super) fn attach_for(&mut self, startup: &mut Startup) -> Result<Vec<WithEdits>, Error> {
        if let Some(files) = startup.on_server.take() {
            let paths = files.paths.clone();
            self.start_on_server(files)?;
            let server = self.session_server().map(|server| (*server).clone());
            // Only the server knows which of the two the first one is.
            let folder = Sought::Folder(server.clone(), paths[0].clone());
            return Ok(self.with_edits([Sought::Files(server, paths), folder]));
        }
        let named = startup.paths.iter();
        let named = named.map(|path| session::absolute(&self.launch_directory, path));
        let named: Vec<_> = named.collect();
        // The first one says which session is shown.
        let first = named.first().cloned();
        let sought = match (&first, &startup.folder) {
            (Some(_), _) => Some(Sought::Files(None, named)),
            (None, Some(folder)) => Some(Sought::Folder(None, folder.clone())),
            (None, None) => None,
        };
        let found = self.with_edits(sought);
        let has_more = startup.source.is_some() || !startup.urls.is_empty();
        if !has_more
            && let Some(session) = self.session_to_go_on(&found, first.as_deref())
            // Otherwise it has just been closed.
            && self.attach_retrying(Some(session)).is_ok()
        {
            return Ok(found);
        }
        let is_explicit = has_more || first.is_some();
        self.attach_startup(is_explicit, startup.folder.clone())?;
        Ok(found)
    }

    /// The sessions with unsaved edits to one of these. They are looked for to help
    /// the user, so nothing fails when that does.
    fn with_edits(&self, sought: impl IntoIterator<Item = Sought>) -> Vec<WithEdits> {
        let Some(shared) = &self.shared else {
            return Vec::new();
        };
        let look = |sought| {
            let look = move |registry: &mut Registry| registry.with_edits(&sought);
            shared.profile().call(look).unwrap_or_default()
        };
        sought.into_iter().flat_map(look).collect()
    }

    /// The first of these sessions that a start shows in place of a new one. When a
    /// file is named, its edits have to suit it: what another program has put there
    /// is what the user wants to see.
    fn session_to_go_on(&mut self, found: &[WithEdits], file: Option<&Path>) -> Option<Id> {
        let from_crash = found.iter().filter(|edits| edits.time.is_some());
        let to_it = from_crash.filter(|edits| file.is_none_or(|file| edits.path == file));
        for edits in to_it {
            if file.is_none() || self.suit_their_file(edits).unwrap_or(false) {
                return Some(edits.session);
            }
        }
        None
    }

    fn suit_their_file(&mut self, edits: &WithEdits) -> Result<bool, Error> {
        let at = edits.at;
        let shared = self.shared.as_ref().ok_or(Error::Closed)?;
        let pinned = shared
            .profile()
            .call(move |registry| registry.pin_kept(at))?;
        let request = Request::Suits(Box::new(OpenKept {
            path: edits.path.clone(),
            texts: pinned.texts,
            format: pinned.kept.format,
            noted: pinned.kept.noted,
            there: None,
        }));
        match self.call_background(request)? {
            Response::Suits(suits) => Ok(suits),
            _ => Err(Error::CorruptStorage),
        }
    }

    /// Say after the start which unsaved edits are back, and where those are to what
    /// the user has named, unless that is on screen.
    pub(super) fn tell_at_start(&mut self, elsewhere: Vec<WithEdits>) {
        let Some(shared) = &self.shared else {
            return;
        };
        let recovered = shared.profile().call(|registry| Ok(registry.recovered()));
        let recovered = recovered.ok().flatten().unwrap_or_default();
        let is_told = |edits: &WithEdits| {
            let mut told = recovered.edits.iter();
            told.any(|told| (told.session, &told.path) == (edits.session, &edits.path))
        };
        let is_other = |edits: &&WithEdits| Some(edits.session) != self.session_scope();
        let others = elsewhere.iter().filter(is_other);
        let others: Vec<_> = others.filter(|edits| !is_told(edits)).collect();
        let mention = mention_text(&others);
        self.tell_recovered(recovered, mention);
    }
}
