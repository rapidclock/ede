//! Clean scratch refresh uses the same bounded history and view mapping as named files.

use super::*;
use crate::editor::refresh::{RefreshView, map_view};

pub(super) struct ScratchRefresh {
    pub(super) tab: TabId,
    authority: LoadAuthority,
    document: DocumentId,
    cancel: Cancellation,
    worker: JoinHandle<Result<(document::PreparedRefresh, RefreshView), Error>>,
}

impl ScratchRefresh {
    pub(super) fn shutdown(self) {
        self.cancel.cancel();
        let _ = self.worker.join();
    }
}

impl Coordinator {
    pub(super) fn prepare_scratch_refresh(
        &mut self,
        tab: TabId,
        authority: LoadAuthority,
        document: DocumentId,
        candidate: DocumentId,
    ) -> Result<(), Error> {
        let result = (|| {
            let Response::RefreshTask(task) =
                self.call_background(Request::PrepareScratchRefresh(document))?
            else {
                return Err(Error::CorruptStorage);
            };
            let input = self.snapshot_of(candidate)?;
            let view = self.refresh_view(tab)?;
            let admitted = self
                .state(tab)
                .ok_or(Error::StaleRevision)?
                .input
                .value
                .clone();
            let cancel = Cancellation::default();
            let token = cancel.clone();
            let worker = thread::Builder::new()
                .name("ede-shared-refresh".into())
                .spawn(move || {
                    let mut prepared = task.run_scratch(input, &token)?;
                    let view = map_view(&mut prepared, view, admitted, &token)?;
                    Ok((prepared, view))
                })?;
            Ok(ScratchRefresh {
                tab,
                authority,
                document,
                cancel,
                worker,
            })
        })();
        self.service.close(candidate);
        match result {
            Ok(refresh) => {
                self.shared.as_mut().ok_or(Error::Closed)?.scratch_refresh = Some(refresh)
            }
            Err(error) => self.shared_open_failed(tab, &error),
        }
        Ok(())
    }

    pub(super) fn poll_scratch_refresh(&mut self) -> Result<bool, Error> {
        let Some(work) = self.shared.as_mut().and_then(|shared| {
            shared
                .scratch_refresh
                .take_if(|work| work.worker.is_finished())
        }) else {
            return Ok(false);
        };
        let ScratchRefresh {
            tab,
            authority,
            document,
            worker,
            ..
        } = work;
        let result = worker.join().unwrap_or(Err(Error::CorruptStorage));
        let loaded = self
            .tabs
            .iter()
            .find(|entry| entry.id == tab)
            .and_then(|entry| entry.shared.as_ref());
        if loaded.is_none_or(|loaded| loaded.authority() != authority || loaded.claim)
            || self
                .state(tab)
                .is_none_or(|state| state.screen.document != Some(document))
        {
            return Ok(true);
        }
        let result =
            result.and_then(|(prepared, view)| self.commit_refresh(tab, document, prepared, view));
        match result {
            Ok(()) => {
                self.acknowledge_shared_open(tab);
                if let Some(state) = self.state_mut(tab) {
                    state.screen.report_routine("Refreshed from session");
                    state.screen.loading = false;
                    state.screen.preview = None;
                }
                self.search.invalidate_documents();
            }
            Err(Error::Busy | Error::Cancelled | Error::StaleRevision) => {
                if let Some(loaded) = self
                    .tabs
                    .iter_mut()
                    .find(|entry| entry.id == tab)
                    .and_then(|entry| entry.shared.as_mut())
                {
                    loaded.pending_load = true;
                }
            }
            Err(error) => self.shared_open_failed(tab, &error),
        }
        Ok(true)
    }
}
