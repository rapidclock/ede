//! Catalog side of remote tab restore.
//!
//! A remote tab's catalog row records its URL. After each complete download
//! or changed check, the coordinator writes the body to an immutable object
//! in the recovery store on a worker thread, then publishes it on the row
//! with [`TabChange::RemoteCache`]; the previous object is reclaimed by the
//! catalog. When the owning window exits, the next window to attach the
//! session adopts the row (see `reap_streams`) and [`Coordinator::restore_remote`]
//! shows the cached body with Poll off.

use super::*;
use crate::recovery::catalog::{
    REMOTE_CACHE_LIMIT, RemoteDetails, RemoteRow,
    registry::{ObjectWriter, ScratchCheckpoint},
};

/// A cached body being written for one remote tab.
pub(in crate::editor) struct CacheSave {
    authority: TabAuthority,
    details: RemoteDetails,
    worker: JoinHandle<io::Result<ScratchCheckpoint>>,
}

impl CacheSave {
    /// Whether the worker has finished and [`Coordinator::finish_cache_save`]
    /// can publish without waiting.
    pub(in crate::editor) fn is_finished(&self) -> bool {
        self.worker.is_finished()
    }
}

impl Coordinator {
    /// Start writing `snapshot` as the cached body of remote tab `id`.
    ///
    /// Returns `None` when the tab has no catalog row of its own, or the body
    /// is larger than the cache limit, so there is nothing to save.
    pub(in crate::editor) fn start_cache_save(
        &self,
        id: TabId,
        snapshot: &Snapshot,
        details: RemoteDetails,
    ) -> Result<Option<CacheSave>, Error> {
        if snapshot.len() > REMOTE_CACHE_LIMIT {
            return Ok(None);
        }
        let Some((authority, writer)) = self.remote_row(id) else {
            return Ok(None);
        };
        let snapshot = snapshot.duplicate_live()?;
        let worker = thread::Builder::new()
            .name("ede-remote-cache".into())
            .spawn(move || writer.prepare(Some(&snapshot), &Cancellation::default()))?;
        Ok(Some(CacheSave {
            authority,
            details,
            worker,
        }))
    }

    /// Publish a finished cache write on the tab's row.
    ///
    /// A row that changed meanwhile (closed, moved, converted) drops the
    /// prepared object. Returns the error to show when publishing failed.
    pub(in crate::editor) fn finish_cache_save(
        &mut self,
        id: TabId,
        save: CacheSave,
    ) -> Option<String> {
        let CacheSave {
            authority,
            details,
            worker,
        } = save;
        let object = match worker.join() {
            Ok(Ok(object)) => object,
            Ok(Err(error)) => return Some(error.to_string()),
            Err(_) => return Some("Cache writer stopped".into()),
        };
        if self.remote_row(id).map(|(at, _)| at) != Some(authority) {
            return None;
        }
        let shared = self.shared.as_ref()?;
        let result = shared.profile.call(move |registry| {
            transact_tab(
                registry,
                TabChange::RemoteCache {
                    at: authority,
                    object,
                    details,
                },
            )
        });
        match result {
            Ok(row) => {
                if let Some(attached) = self
                    .tabs
                    .iter_mut()
                    .find(|tab| tab.id == id)
                    .and_then(|tab| tab.shared.as_mut())
                {
                    attached.row = row;
                }
                None
            }
            Err(error) => Some(error.to_string()),
        }
    }

    /// The authority of tab `id`'s remote row, when this window owns it.
    fn remote_row(&self, id: TabId) -> Option<(TabAuthority, ObjectWriter)> {
        let shared = self.shared.as_ref()?;
        let attached = self.tabs.iter().find(|tab| tab.id == id)?.shared.as_ref()?;
        match &attached.row.kind {
            TabKind::Stream {
                owner,
                remote: Some(_),
                ..
            } if *owner == shared.profile.instance => Some((
                TabAuthority::from(&attached.row),
                shared.profile.objects.clone(),
            )),
            _ => None,
        }
    }

    /// Whether tab `id` has a cached body that a later session will restore.
    pub(in crate::editor) fn remote_cache_saved(&self, id: TabId) -> bool {
        self.tabs
            .iter()
            .find(|tab| tab.id == id)
            .and_then(|tab| tab.shared.as_ref())
            .is_some_and(|attached| {
                matches!(
                    &attached.row.kind,
                    TabKind::Stream { remote: Some(remote), .. } if remote.cache.is_some()
                )
            })
    }

    /// The rows of the session this window shows, as the catalog has them.
    #[cfg(test)]
    pub(in crate::editor) fn catalog_rows(&self) -> Vec<CatalogTab> {
        let shared = self.shared.as_ref().expect("shared profile");
        let session = self.session_scope();
        shared
            .profile
            .call(move |registry| registry.snapshot(session, None))
            .unwrap()
            .map_or_else(Vec::new, |view| view.tabs)
    }

    /// Where an adopted remote row's cached body is stored.
    pub(in crate::editor) fn remote_cache_path(&self, remote: &RemoteRow) -> Option<PathBuf> {
        let cache = remote.cache.as_ref()?;
        let shared = self.shared.as_ref()?;
        Some(
            shared
                .profile
                .objects
                .object_path(cache.creator, cache.object),
        )
    }
}
