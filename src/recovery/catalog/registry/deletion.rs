//! What a folder-panel delete would affect in other windows.
//!
//! Before a file or folder is deleted from a folder session's side panel,
//! the deleting window checks its own tabs and asks the registry about every
//! other live window of the profile: which tabs at or under the target hold
//! unsaved edits (they need an extra confirmation), and whether any of them
//! is being saved, or has reserved a Save As path under the target (the
//! delete must wait).

use super::{Reader, Record, Registry, lock_file};
use crate::{document::Cancellation, editor::shared::DeleteTarget, recovery::catalog::TabKind};
use std::{collections::HashMap, io, path::PathBuf};

/// Other windows' work at or under a delete target.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct DeleteSurvey {
    /// Paths of tabs with unsaved edits in another window.
    pub(crate) dirty: Vec<PathBuf>,
    /// A path another window is saving to, if any.
    pub(crate) saving: Option<PathBuf>,
}

impl Registry {
    /// Survey other live windows' claims on tabs at or under `target`.
    pub(crate) fn delete_survey(&self, target: &DeleteTarget) -> io::Result<DeleteSurvey> {
        let _guard = lock_file(&self.lock, &Cancellation::default())?;
        let path = self.path();
        self.verify(&path)?;
        let mut rows = HashMap::new();
        for row in Reader::open(&path)? {
            let Record::Tab(tab) = row? else {
                continue;
            };
            if let TabKind::Named { path: file, .. } = &tab.kind
                && target.contains(file)
            {
                rows.insert(tab.id, file.clone());
            }
        }
        let mut survey = DeleteSurvey::default();
        self.scan_peers(
            |_| Ok(()),
            |_, claim| {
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
