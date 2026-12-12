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
    pub(in crate::editor) fn admit_shared_save(
        &mut self,
        tab: TabId,
        rebind: Option<PathBuf>,
        copy: bool,
    ) -> Result<Option<SaveReservation>, Error> {
        let Some(attached) = self
            .tabs
            .iter()
            .find(|entry| entry.id == tab)
            .and_then(|entry| entry.shared.as_ref())
        else {
            return Ok(None);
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
        Ok(reservation)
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
