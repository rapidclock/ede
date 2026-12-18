//! Save jobs are admitted against current membership before their filesystem publication.

use super::*;
use crate::recovery::profile::transact_protected_tab;

#[derive(Clone, Copy)]
pub(in crate::editor) struct SaveReservation {
    at: TabAuthority,
    request: Id,
}

pub(in crate::editor) struct PendingSave {
    pub(in crate::editor) reservation: SaveReservation,
    pub(in crate::editor) settlement: SaveSettlement,
}

pub(in crate::editor) enum SaveSettlement {
    Release,
    UncertainFile,
    ConfirmedCopy(PathBuf),
}

impl Coordinator {
    /// Admit a save of `tab` against the catalog. A Save As (`rebind`)
    /// returns its reservation. A save in place also advertises its path to
    /// peers, so a peer's rename or delete above it waits; the returned
    /// authority ends that with [`Coordinator::release_save_in_place`].
    pub(in crate::editor) fn admit_shared_save(
        &mut self,
        tab: TabId,
        rebind: Option<PathBuf>,
        copy: bool,
    ) -> Result<(Option<SaveReservation>, Option<TabAuthority>), Error> {
        let in_place = (rebind.is_none() && !copy)
            .then(|| self.tab_path(tab))
            .flatten();
        let Some(attached) = self
            .tabs
            .iter()
            .find(|entry| entry.id == tab)
            .and_then(|entry| entry.shared.as_ref())
        else {
            return Ok((None, None));
        };
        if attached.loaded != Some(attached.authority()) || (attached.conflicted && !copy) {
            return Err(Error::StaleRevision);
        }
        let at = TabAuthority::from(&attached.row);
        let base = if copy { None } else { attached.content() };
        let reservation = rebind
            .as_ref()
            .map(|_| Id::fresh().map(|request| SaveReservation { at, request }))
            .transpose()?;
        let advertised = in_place.is_some();
        let shared = self.shared.as_ref().ok_or(Error::Closed)?;
        shared.profile.call(move |registry| {
            if let Some((reservation, destination)) = reservation.zip(rebind) {
                registry.reserve_save_as(at, base, reservation.request, destination)
            } else {
                registry.claim(at, base, Work::Dirty)
            }
        })?;
        if reservation.is_none()
            && let Some(attached) = self
                .tabs
                .iter_mut()
                .find(|entry| entry.id == tab)
                .and_then(|entry| entry.shared.as_mut())
        {
            attached.claim = true;
        }
        // After the dirty claim is recorded above, so a failure here leaves
        // nothing the window does not know about.
        if let Some(path) = in_place {
            let shared = self.shared.as_ref().ok_or(Error::Closed)?;
            // A rename or delete in any window holds the file-save lock from
            // its check of other windows until the catalog agrees with the
            // disk. Waiting for it here means this save sees either the old
            // name (and the rename is refused) or the new one (and the save
            // is refused as renamed), never a folder that is half moved.
            let lock = crate::recovery::open_file_save_lock(&shared.root)?;
            let _guard = crate::recovery::lock_file(&lock, &Cancellation::default())?;
            shared
                .profile
                .call(move |registry| registry.claim_save_in_place(at, path))?;
        }
        Ok((reservation, advertised.then_some(at)))
    }

    /// End an in-place save's advertisement to peers.
    pub(in crate::editor) fn release_save_in_place(&self, at: TabAuthority) -> Result<(), Error> {
        self.shared
            .as_ref()
            .ok_or(Error::Closed)?
            .profile
            .call(move |registry| registry.release_save_in_place(at))?;
        Ok(())
    }

    pub(in crate::editor) fn release_shared_save(
        &self,
        reservation: SaveReservation,
    ) -> Result<(), Error> {
        self.shared
            .as_ref()
            .ok_or(Error::Closed)?
            .profile
            .call(move |registry| {
                registry.release(reservation.at, Work::Transition(reservation.request))
            })?;
        Ok(())
    }

    /// Publish a new named membership after the create-only file has been confirmed.
    pub(in crate::editor) fn confirm_shared_save_as(
        &mut self,
        tab: TabId,
        reservation: SaveReservation,
        path: &Path,
    ) -> Result<(), Error> {
        let dirty = self.state(tab).is_some_and(|state| state.screen.modified);
        let path = path.to_owned();
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        let row = shared.profile.call(move |registry| {
            let confirmed = if registry.pending() == Some(reservation.request) {
                registry.resolve(reservation.request)?;
                Some(registry.published_tab(reservation.request)?)
            } else {
                registry.converted_save_as(reservation.at, reservation.request, &path)?
            };
            let row = if let Some(row) = confirmed {
                row
            } else {
                transact_protected_tab(
                    registry,
                    reservation.request,
                    TabChange::Convert {
                        at: reservation.at,
                        kind: NewTab::Named(path),
                    },
                )?
            };
            registry.rebind_work(
                reservation.at,
                TabAuthority::from(&row),
                reservation.request,
                dirty,
            )?;
            Ok(row)
        })?;
        if let Some(attached) = self
            .tabs
            .iter_mut()
            .find(|entry| entry.id == tab)
            .and_then(|entry| entry.shared.as_mut())
        {
            attached.row = row;
            attached.claim = dirty;
            attached.loaded = Some(attached.authority());
            if let Some((pending, authority)) = &mut shared.close_guard
                && *pending == tab
            {
                *authority = attached.authority();
            }
        }
        shared.refresh_after_publication();
        Ok(())
    }
}
