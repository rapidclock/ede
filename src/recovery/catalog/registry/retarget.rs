//! Retargeting named tabs after a file or folder is renamed on disk.
//!
//! A rename in a folder session's side panel moves an entry within its
//! folder. Every named tab in the profile, in any session, whose path is the
//! renamed entry or lies inside a renamed folder must follow it, so no tab is
//! left pointing at a path that no longer exists.
//!
//! Retargeted rows keep their identity and membership revision. Other
//! windows' claims (unsaved edits) name a row by that authority, so keeping it
//! lets those windows keep their edits and save them to the new path. Peers
//! notice the new path when they next observe the catalog generation.

use super::{Reader, Record, Registry, TabUpdate, Update, invalid, lock_file};
use crate::{
    document::Cancellation,
    recovery::{Id, catalog::TabKind},
};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

/// The longest path a retargeted row may hold, matching Save As reservations.
const MAX_PATH_BYTES: usize = 16 << 10;

/// `path` with its `from` prefix replaced by `to`, if it is `from` or lies
/// inside it. Components are compared exactly (native bytes).
pub(crate) fn rebase(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    Some(if rest.as_os_str().is_empty() {
        to.to_path_buf()
    } else {
        to.join(rest)
    })
}

impl Registry {
    /// Check, before anything moves on disk, that renaming `from` to `to`
    /// can be followed by every tab: no other window is saving an affected
    /// tab or has reserved a Save As path inside `from`, and no session would
    /// end up with two tabs for one path.
    pub(crate) fn check_retarget(&self, from: &Path, to: &Path) -> io::Result<()> {
        let _guard = lock_file(&self.lock, &Cancellation::default())?;
        let path = self.path();
        self.verify(&path)?;
        self.retargeted_rows(&path, from, to).map(|_| ())
    }

    /// The catalog update for a rename: every affected row with its new path.
    pub(super) fn prepare_retarget(
        &self,
        path: &Path,
        from: &Path,
        to: &Path,
    ) -> io::Result<Update> {
        let tabs = self
            .retargeted_rows(path, from, to)?
            .into_iter()
            .map(|tab| TabUpdate {
                replaces: Some(tab.id),
                replacement: Some(tab),
            })
            .collect();
        Ok(Update {
            sessions: Vec::new(),
            tabs,
            removed: None,
        })
    }

    /// Affected rows with their paths already rebased, after checking peers
    /// and per-session path uniqueness.
    fn retargeted_rows(&self, path: &Path, from: &Path, to: &Path) -> io::Result<Vec<super::Tab>> {
        if !from.is_absolute() || !to.is_absolute() || from == to {
            return Err(invalid("Invalid rename paths"));
        }
        let mut moved = Vec::new();
        // Paths of the rows that stay where they are, per session.
        let mut staying: HashMap<Id, HashSet<OsString>> = HashMap::new();
        for row in Reader::open(path)? {
            let Record::Tab(mut tab) = row? else {
                continue;
            };
            let TabKind::Named { path: current, .. } = &mut tab.kind else {
                continue;
            };
            match rebase(current, from, to) {
                Some(rebased) => {
                    if rebased.as_os_str().len() > MAX_PATH_BYTES {
                        return Err(invalid("The new path is too long for an open tab"));
                    }
                    *current = rebased;
                    moved.push(tab);
                }
                None => {
                    staying
                        .entry(tab.session)
                        .or_default()
                        .insert(current.clone().into_os_string());
                }
            }
        }
        for tab in &moved {
            if let TabKind::Named { path: rebased, .. } = &tab.kind
                && staying
                    .get(&tab.session)
                    .is_some_and(|paths| paths.contains(rebased.as_os_str()))
            {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "A tab for the new name is already open",
                ));
            }
        }
        let ids: Vec<Id> = moved.iter().map(|tab| tab.id).collect();
        self.check_peer_retarget(&ids, from)?;
        Ok(moved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebase_replaces_whole_components_only() {
        let from = Path::new("/p/src");
        let to = Path::new("/p/lib");
        assert_eq!(rebase(from, from, to).as_deref(), Some(to));
        assert_eq!(
            rebase(Path::new("/p/src/a/b.rs"), from, to).as_deref(),
            Some(Path::new("/p/lib/a/b.rs"))
        );
        assert_eq!(rebase(Path::new("/p/srcs/a.rs"), from, to), None);
        assert_eq!(rebase(Path::new("/p/a.rs"), from, to), None);
    }
}
