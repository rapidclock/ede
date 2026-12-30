//! What a folder-panel delete would affect in other windows.
//!
//! Before a file or folder is deleted from a folder session's side panel,
//! the deleting window checks its own tabs and asks the registry about every
//! other live window of the profile: which tabs at or under the target hold
//! unsaved edits (they need an extra confirmation), and whether any of them
//! is being saved, or has reserved a Save As path under the target (the
//! delete must wait).

use super::Registry;
use crate::{editor::shared::DeleteTarget, recovery::catalog::TabKind};
use std::{collections::HashMap, io, path::PathBuf};

/// Other windows' work at or under a delete target.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DeleteSurvey {
    /// Paths of tabs with unsaved edits in another window, or with kept edits.
    pub(crate) dirty: Vec<PathBuf>,
    /// A path another window is saving to, if any.
    pub(crate) saving: Option<PathBuf>,
}

impl Registry {
    /// Survey other live windows' claims on tabs at or under `target`, and the kept
    /// edits to files there.
    pub(crate) fn delete_survey(&self, target: &DeleteTarget) -> io::Result<DeleteSurvey> {
        let catalog = self.catalog.verify()?;
        let mut rows = HashMap::new();
        let records = catalog.records();
        // A path of a server is not one of this computer.
        let is_there =
            |session| super::retarget::is_same_computer(records.server(session), target.server());
        let mut survey = DeleteSurvey::default();
        for tab in records.tabs() {
            if let TabKind::Named {
                path: file, kept, ..
            } = &tab.kind
                && is_there(tab.session)
                && target.contains(file)
            {
                rows.insert(tab.id, file.clone());
                if kept.is_some() {
                    survey.dirty.push(file.clone());
                }
            }
        }
        self.scan_peers(
            |_| Ok(()),
            |_, claim| {
                if !is_there(claim.at.session) {
                    return Ok(());
                }
                if let Some(file) = rows.get(&claim.at.id) {
                    if claim.transition.is_some() {
                        survey.saving.get_or_insert_with(|| file.clone());
                    } else if claim.dirty {
                        survey.dirty.push(file.clone());
                    }
                }
                if let Some(destination) = claim.destination()
                    && target.contains(destination)
                {
                    survey
                        .saving
                        .get_or_insert_with(|| destination.to_path_buf());
                }
                Ok(())
            },
        )?;
        Ok(survey)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        editor::shared::{DeleteTarget, identify},
        recovery::{
            Id, Options,
            catalog::registry::{NewTab, Registry, TabAuthority, TabChange, Work},
            profile::transact_tab,
        },
    };
    use std::fs;

    /// F12: another window's work on a file inside a delete target is
    /// surveyed: a running save (even of an edited file, and to a path
    /// outside the target) makes the delete wait, and edits alone ask for
    /// confirmation.
    #[test]
    fn peer_work_inside_the_target_is_surveyed() {
        let directory = tempfile::tempdir().unwrap();
        let options = Options {
            root: directory.path().join("state"),
            reserve_bytes: 0,
            ..Options::default()
        };
        let mut owner = Registry::open(options.clone()).unwrap();
        let mut peer = Registry::open(options).unwrap();
        let folder = directory.path().join("f");
        fs::create_dir(&folder).unwrap();
        let file = folder.join("a.txt");
        fs::write(&file, "a").unwrap();
        let session = owner.page(None).unwrap()[0].id;
        let row = transact_tab(
            &mut owner,
            TabChange::Add {
                session,
                id: Id::fresh().unwrap(),
                kind: NewTab::Named(file.clone()),
            },
        )
        .unwrap();
        let at = TabAuthority::from(&row);
        let target = DeleteTarget::new(&folder, identify(&folder).unwrap());

        peer.claim(at, None, Work::Dirty).unwrap();
        let survey = owner.delete_survey(&target).unwrap();
        assert_eq!(survey.dirty, std::slice::from_ref(&file));
        assert_eq!(survey.saving, None);

        let outside = directory.path().join("copy.txt");
        peer.reserve_save_as(at, None, Id::fresh().unwrap(), outside)
            .unwrap();
        let survey = owner.delete_survey(&target).unwrap();
        assert_eq!(survey.saving, Some(file), "the save must finish first");
        assert!(survey.dirty.is_empty(), "{:?}", survey.dirty);

        // The surveying window's own work is not counted.
        let survey = peer.delete_survey(&target).unwrap();
        assert_eq!(survey, Default::default());
    }
}
