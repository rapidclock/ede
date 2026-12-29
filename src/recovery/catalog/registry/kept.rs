//! Edits to files on servers that are kept when ede is quit (see
//! [`Kept`]).
//!
//! Their texts are prepared on a worker, outside of the registry lock, as those
//! of scratches are. [`TabChange::Keep`](super::TabChange::Keep) puts them on
//! the tab's row, which has the two or three files from then on, and
//! [`TabChange::EndKept`](super::TabChange::EndKept) takes them off.

use super::{ObjectWriter, Records, Registry, ScratchCheckpoint, Tab, TabAuthority, invalid, tabs};
use crate::{
    document::{Cancellation, KeptEdits, Noted, StoredText},
    recovery::{
        Id,
        catalog::{Kept, Stored, TabKind},
        private_open,
    },
};
use std::{fs, io};

/// The texts of kept edits in the recovery store, synced and without a row yet.
pub(crate) struct KeptCheckpoint {
    base: ScratchCheckpoint,
    text: ScratchCheckpoint,
    cut: Option<ScratchCheckpoint>,
    noted: Noted,
}

/// Kept edits as the catalog has them, with their files open: the base, the
/// text and the text of the save that was cut off.
pub(crate) struct PinnedKept {
    pub(crate) kept: Kept,
    pub(crate) texts: io::Result<(StoredText, StoredText, Option<StoredText>)>,
}

/// Which of several kept edits, as a tab can get others later.
pub(crate) type KeptId = Id;

impl Kept {
    /// Every checkpoint gets a new object, so its text tells them apart.
    pub(crate) fn id(&self) -> KeptId {
        self.text.object
    }
}

impl ObjectWriter {
    /// Write the texts of kept edits. When one can not be written, none of
    /// them is left.
    pub(crate) fn prepare_kept(
        &self,
        edits: KeptEdits,
        cancel: &Cancellation,
    ) -> io::Result<KeptCheckpoint> {
        let KeptEdits {
            base,
            text,
            cut,
            noted,
        } = edits;
        Ok(KeptCheckpoint {
            base: self.prepare(Some(&base), cancel)?,
            text: self.prepare(Some(&text), cancel)?,
            cut: cut
                .map(|cut| self.prepare(Some(&cut), cancel))
                .transpose()?,
            noted,
        })
    }
}

fn gone() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "The tab has no such kept edits")
}

impl Registry {
    /// The kept edits of a tab, with their files. A file stays readable while
    /// another window ends them.
    pub(crate) fn pin_kept(&self, at: TabAuthority) -> io::Result<PinnedKept> {
        let catalog = self.catalog.verify()?;
        let tab = tabs::require_tab(catalog.records(), at)?;
        let kept = tab.kind.kept().ok_or_else(gone)?.clone();
        let open = |text: Stored| {
            let path = self.options.object_path(text.creator, text.object);
            Ok::<_, io::Error>(StoredText {
                file: private_open(&path, false)?,
                len: text.len,
                check: text.check,
            })
        };
        let texts = (|| {
            Ok((
                open(kept.base)?,
                open(kept.text)?,
                kept.cut.map(open).transpose()?,
            ))
        })();
        Ok(PinnedKept { kept, texts })
    }

    /// The row `at` with these edits. Those that it had are replaced when they
    /// are the ones that this Instance has `restored`. Those of another window
    /// are not in the new ones and would be lost.
    pub(super) fn with_kept(
        &self,
        rows: &Records,
        at: TabAuthority,
        edits: KeptCheckpoint,
        restored: Option<KeptId>,
    ) -> io::Result<Tab> {
        let mut tab = tabs::require_tab(rows, at)?.clone();
        if rows.server(tab.session).is_none() {
            return Err(invalid("Only edits to a file on a server are kept"));
        }
        let TabKind::Named { kept, .. } = &mut tab.kind else {
            return Err(tabs::stale_tab());
        };
        if kept
            .as_ref()
            .is_some_and(|kept| Some(kept.id()) != restored)
        {
            return Err(io::Error::other(
                "Another window has kept edits to this file already",
            ));
        }
        let KeptCheckpoint {
            base,
            text,
            cut,
            noted,
        } = edits;
        let format = text.format;
        let mut stored = Vec::new();
        let installed = [Some(base), Some(text), cut]
            .into_iter()
            .flatten()
            .try_for_each(|checkpoint| {
                let (len, check) = (checkpoint.len, checkpoint.check);
                stored.push(Stored {
                    creator: self.instance,
                    object: self.persist(checkpoint)?,
                    len,
                    check,
                });
                Ok(())
            })
            .and_then(|()| self.sync_objects());
        if let Err(error) = installed {
            for text in stored {
                let _ = fs::remove_file(self.options.object_path(text.creator, text.object));
            }
            return Err(error);
        }
        *kept = Some(Box::new(Kept {
            base: stored[0],
            text: stored[1],
            cut: stored.get(2).copied(),
            format,
            noted,
        }));
        Ok(tab)
    }

    /// The row `at` without the kept edits `ended`.
    pub(super) fn without_kept(rows: &Records, at: TabAuthority, ended: KeptId) -> io::Result<Tab> {
        let mut tab = tabs::require_tab(rows, at)?.clone();
        match &mut tab.kind {
            TabKind::Named { kept, .. } if kept.as_ref().is_some_and(|kept| kept.id() == ended) => {
                *kept = None;
                Ok(tab)
            }
            _ => Err(gone()),
        }
    }
}
