//! Save jobs are admitted against current membership before their filesystem publication.

use super::*;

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
    ///
    /// A save in place needs the profile's file-save lock for that. When
    /// another window holds it (a save publishing, a rename or delete
    /// committing), nothing is claimed and `None` is returned: the caller
    /// tries again later instead of blocking the window.
    #[allow(clippy::type_complexity)] // (reservation, in-place authority), or wait.
    pub(in crate::editor) fn admit_shared_save(
        &mut self,
        tab: TabId,
        rebind: Option<PathBuf>,
        copy: bool,
    ) -> Result<Option<(Option<SaveReservation>, Option<TabAuthority>)>, Error> {
        let in_place = (rebind.is_none() && !copy)
            .then(|| self.tab_path(tab))
            .flatten();
        let Some(attached) = self
            .tabs
            .with_id(tab)
            .and_then(|entry| entry.shared.as_ref())
        else {
            return Ok(Some((None, None)));
        };
        if attached.loaded != Some(attached.authority()) || (attached.conflicted && !copy) {
            return Err(Error::StaleRevision);
        }
        // A rename or delete in any window holds the file-save lock from its
        // check of other windows until the catalog agrees with the disk.
        // Holding it through the claims below means this save sees either
        // the old name (and the rename is refused) or the new one (and the
        // save is refused as renamed), never a folder that is half moved.
        let lock = match &in_place {
            Some(_) => Some(crate::recovery::open_file_save_lock(
                &self.shared.as_ref().ok_or(Error::Closed)?.root,
            )?),
            None => None,
        };
        let _guard = match &lock {
            Some(lock) => match crate::recovery::try_lock_file(lock)? {
                Some(guard) => Some(guard),
                None => return Ok(None),
            },
            None => None,
        };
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
                .with_id_mut(tab)
                .and_then(|entry| entry.shared.as_mut())
        {
            attached.claim = true;
        }
        // After the dirty claim is recorded above, so a failure here leaves
        // nothing the window does not know about.
        if let Some(path) = in_place {
            let shared = self.shared.as_ref().ok_or(Error::Closed)?;
            let stale = path.clone();
            if let Err(error) = shared
                .profile
                .call(move |registry| registry.claim_save_in_place(at, path))
            {
                // Refused as renamed: nothing is written under the old
                // name. Follow the row now, so that saving again works.
                if error.kind() == io::ErrorKind::WouldBlock {
                    self.follow_renamed_row(tab, at, &stale);
                }
                return Err(error.into());
            }
        }
        Ok(Some((reservation, advertised.then_some(at))))
    }

    /// Point `tab`, which still names `stale`, at the path its catalog row
    /// has now, after a save of it was refused because a peer renamed the
    /// file.
    ///
    /// A window normally follows a rename when it next observes the
    /// catalog. A save can get there first, and a tab can be left behind
    /// (its retarget failed, or its session is one this window does not
    /// poll); without this, every later Save would be refused the same way.
    /// The caller holds the file-save lock, so no rename is part way
    /// through: the row's path is where the file is.
    fn follow_renamed_row(&mut self, tab: TabId, at: TabAuthority, stale: &Path) {
        let Some(shared) = &self.shared else {
            return;
        };
        let Ok((_, rows)) = shared
            .profile
            .call(move |registry| registry.departed(&[], &[at.id]))
        else {
            return;
        };
        if let Some(row) = rows.into_iter().find(|row| TabAuthority::from(row) == at)
            && let TabKind::Named { path: current, .. } = row.kind
            && current != stale
        {
            self.retarget_tab(tab, stale, &current);
            // An observation already in flight may predate the rename and
            // would move the tab back for one poll: ask for a fresh one.
            if let Some(shared) = &mut self.shared {
                shared.refresh_after_publication();
            }
        }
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
    /// Returns what is wrong when only the disk's confirmation of it is open:
    /// the tab has its new row then, as in every other window. Should the disk
    /// not keep the change, it is a scratch again, beside the file.
    pub(in crate::editor) fn confirm_shared_save_as(
        &mut self,
        tab: TabId,
        reservation: SaveReservation,
        path: &Path,
    ) -> Result<Option<io::Error>, Error> {
        let dirty = self.state(tab).is_some_and(|state| state.screen.modified);
        let path = path.to_owned();
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        let (row, unconfirmed) = shared.profile.call(move |registry| {
            let confirmed = if registry.pending() == Some(reservation.request) {
                registry.resolve(reservation.request)?;
                Some(registry.published_tab(reservation.request)?)
            } else {
                registry.converted_save_as(reservation.at, reservation.request, &path)?
            };
            let (row, unconfirmed) = if let Some(row) = confirmed {
                (row, None)
            } else {
                let change = Change::Tab(TabChange::Convert {
                    at: reservation.at,
                    kind: NewTab::Named(path),
                });
                let made = transact_made(registry, reservation.request, change);
                if made.is_err() {
                    registry.protect_receipt(reservation.request);
                }
                let (_, unconfirmed) = made?;
                (registry.published_tab(reservation.request)?, unconfirmed)
            };
            registry.rebind_work(
                reservation.at,
                TabAuthority::from(&row),
                reservation.request,
                dirty,
            )?;
            Ok((row, unconfirmed))
        })?;
        shared.refresh_after_publication();
        let mut guard = shared.close_guard.take();
        self.adopt_own_row(tab, |attached| {
            attached.row = row;
            attached.claim = dirty;
            attached.loaded = Some(attached.authority());
            if let Some(guard) = &mut guard
                && guard.tab == tab
            {
                guard.authority = attached.authority();
            }
        });
        if let Some(shared) = &mut self.shared {
            shared.close_guard = guard;
        }
        // What was typed meanwhile is no longer stored as a tab without a file.
        self.backups.hurry();
        Ok(unconfirmed)
    }
}
