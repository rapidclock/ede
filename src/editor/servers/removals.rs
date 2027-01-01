//! Delete in the folder of a session on a server.
//!
//! What the user hears of it is the same as on this computer (see
//! [`shared`](crate::editor::shared)), and so is what speaks against it. As the
//! server has to be asked, it goes on in steps while the user works:
//!
//! 1. The server says where the paths of the tabs lead to.
//! 2. Nothing in the entry may be saving, in any window, and the user has to
//!    know of every tab in it with unsaved edits. The lock for saves on servers
//!    is held for that, so that no save is at its last steps.
//! 3. A thread removes what was counted, and nothing else (see
//!    [`noted`](super::noted)).
//!
//! All of it needs a connection. When that ends in the middle, the rest stays on
//! the server. Nothing is done later by itself. The user can give it up while the
//! dialog waits. If the thread has just begun by then, it stops, and the user
//! hears how far it came.

use super::{
    entries::{LOOKS, Looking, Places, look_for, reached},
    noted::{Noted, Open, Stopped},
    *,
};
use crate::{
    editor::shared::{
        Confirmed, DeleteReply, DeleteRequest, DeleteTarget, ROOT_NOT_DELETED, failed_message,
        shown,
    },
    recovery::{ServerSaves, catalog::registry::Resolved},
};

/// A deletion that is not running yet.
pub(super) struct Removal {
    /// The number of the panel's request.
    id: u64,
    pub(super) server: Server,
    /// The entry, as the panel names it.
    path: PathBuf,
    /// The opened folder.
    root: PathBuf,
    noted: Arc<Noted>,
    /// The files whose unsaved edits the user agreed to lose.
    confirmed: Option<Vec<PathBuf>>,
    /// The user no longer wants it.
    cancel: Cancellation,
    stage: Stage,
}

enum Stage {
    /// The server says where the paths lead to. It was asked this often.
    Looking(u8, Looking),
    /// The next step waits until no save on a server is at its last ones.
    Waiting(u8, Places),
}

impl Removal {
    pub(super) fn stop(self) {
        if let Stage::Looking(_, task) = self.stage {
            task.stop();
        }
    }

    /// Whether it waits until it can take the lock.
    #[cfg(test)]
    pub(super) fn waits_for_lock(&self) -> bool {
        matches!(self.stage, Stage::Waiting(..))
    }

    /// What it deletes, with what the server said about the paths of the tabs.
    fn target(&self, places: &Places) -> DeleteTarget {
        let leads_to = Resolved::There(self.server.clone(), places.leads_to.clone());
        DeleteTarget::with(&self.path, self.noted.is_link(), leads_to)
    }

    /// Whether the way to it still leads to what the user was asked about, and
    /// that is not the opened folder or one that holds it.
    fn check_place(&self, places: &Places) -> Result<(), String> {
        let real = reached(&self.path, places).ok_or("The folder no longer exists.")?;
        if real.as_os_str() != self.noted.real().as_os_str() {
            let changed = message(Stopped::Changed, &self.name(), &self.server.name, false);
            return Err(changed);
        }
        let root = places.leads_to.get(&self.root);
        if !self.noted.is_link() && root.is_none_or(|root| root.starts_with(&real)) {
            return Err(ROOT_NOT_DELETED.into());
        }
        Ok(())
    }

    /// The entry's name, as the user reads it.
    fn name(&self) -> String {
        shown(self.path.file_name().unwrap_or_default())
    }
}

/// How many entries, for a message.
fn entries(count: usize) -> String {
    match count {
        1 => "1 entry".into(),
        count => format!("{count} entries"),
    }
}

/// The message for a deletion of `name` that has stopped, because the user wanted
/// that or not.
fn message(stopped: Stopped, name: &str, server: &str, is_given_up: bool) -> String {
    match stopped {
        Stopped::Changed | Stopped::Moved(0) => {
            format!("{name} changed on {server}; nothing was deleted")
        }
        Stopped::Moved(removed) => format!(
            "{name} changed on {server}; deletion stopped after {}",
            entries(removed)
        ),
        Stopped::Failed {
            path,
            reason,
            removed,
        } => failed_message(&path, &reason, removed),
        Stopped::Cut {
            removed,
            without_answer,
        } => {
            let ended = if is_given_up { "stopped" } else { "cut off" };
            let start = format!("Delete of {name} was {ended}");
            let count = entries(removed);
            match without_answer {
                Open::Itself => format!("{start}. It may be gone from {server}."),
                Open::Nothing if removed == 0 => format!("{start}. It is still on {server}."),
                Open::Nothing => format!("{start} after {count}. The rest is still on {server}."),
                Open::Inside if removed == 0 => {
                    format!("{start}. Some of it may be gone from {server}.")
                }
                Open::Inside => {
                    format!("{start} after at least {count}. The rest is still on {server}.")
                }
            }
        }
    }
}

impl Coordinator {
    /// The user has confirmed to delete this on a server. An error when that
    /// can not even begin.
    pub(in crate::editor) fn delete_on_server(
        &mut self,
        request: DeleteRequest,
    ) -> Result<(), String> {
        let DeleteRequest {
            id,
            path,
            root,
            entry,
            confirmed,
            cancel,
        } = request;
        let Confirmed::There(server, noted) = entry else {
            return Err("No server".into());
        };
        let files = self.files_now(&server)?;
        let asked = self.paths_there(&server, &path, &root)?;
        let stage = Stage::Looking(1, look_for(files, &path, asked)?);
        self.servers.removals.push(Removal {
            id,
            server,
            path,
            root,
            noted,
            confirmed,
            cancel,
            stage,
        });
        Ok(())
    }

    /// Go on with the deletions that are not running yet.
    pub(super) fn poll_removals(&mut self) -> bool {
        let mut changed = false;
        for mut removal in std::mem::take(&mut self.servers.removals) {
            if removal.cancel.is_cancelled() {
                // Nobody waits for an answer.
                removal.stop();
                changed = true;
                continue;
            }
            let reply = match self.go_on_with_removal(&mut removal) {
                Ok(None) => {
                    self.servers.removals.push(removal);
                    continue;
                }
                Ok(Some(reply)) => reply,
                Err(reason) => DeleteReply::Refused(reason),
            };
            self.event(Event::FolderDelete(removal.id, reply));
            changed = true;
        }
        if changed {
            self.release_servers();
        }
        changed
    }

    /// The next step of this one. An answer when there are no more steps.
    fn go_on_with_removal(&mut self, removal: &mut Removal) -> Result<Option<DeleteReply>, String> {
        if let Stage::Looking(looks, task) = &mut removal.stage {
            let Some(places) = task.result() else {
                return Ok(None);
            };
            let places = places.map_err(|error| error.to_string())??;
            removal.stage = Stage::Waiting(*looks, places);
        }
        let Stage::Waiting(looks, places) = &removal.stage else {
            return Ok(None);
        };
        let files = self.files_now(&removal.server)?;
        // The lock can be with a save of this window that goes into the entry.
        let target = removal.target(places);
        let unsaved = self.unsaved_in(&target)?;
        let profile = self.shared.as_ref().map(|shared| shared.root().to_owned());
        let lock = ServerSaves::try_hold(profile.as_deref()).map_err(|error| error.to_string())?;
        // The lock goes as soon as the thread runs. A long deletion must not
        // keep every window from saving.
        let Some(_lock) = lock else {
            return Ok(None);
        };
        let asked = self.paths_there(&removal.server, &removal.path, &removal.root)?;
        if !asked.is_subset(&places.asked) {
            if *looks >= LOOKS {
                let name = removal.name();
                return Err(format!("Tabs in {name} are opening. Try again."));
            }
            let task = look_for(files, &removal.path, asked)?;
            removal.stage = Stage::Looking(looks + 1, task);
            return Ok(None);
        }
        removal.check_place(places)?;
        let confirmed = removal.confirmed.as_deref();
        if let Err(reply) = self.check_delete(&target, unsaved, &removal.root, confirmed) {
            return Ok(Some(reply));
        }
        let name = removal.name();
        let (noted, shown) = (removal.noted.clone(), name.clone());
        let server = removal.server.name.clone();
        let cancel = removal.cancel.clone();
        // From here on no save may begin in it, by whatever path.
        let removing = files.removing(noted.real().to_owned());
        let reply = self.run_delete(removal.id, name, target, move |progress| {
            let removed = noted.remove(&files, progress, &|| cancel.is_cancelled());
            drop(removing);
            removed.map_err(|stopped| message(stopped, &shown, &server, cancel.is_cancelled()))
        });
        Ok(Some(reply))
    }
}
