//! Recovery navigation for overflow scratches in the active shared session.

use super::*;

impl Coordinator {
    pub(in crate::editor) fn list_shared_recovery(
        &mut self,
        generation: u64,
        cursor: Option<(u64, Id)>,
        previous: bool,
    ) -> Result<(), Error> {
        let session = self.session_scope().ok_or(Error::StaleRevision)?;
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        let rows = shared
            .profile
            .call(move |registry| registry.recovery_page(session, cursor, previous))?;
        let before = rows.first().map(|tab| (tab.order, tab.id));
        let after = rows.last().map(|tab| (tab.order, tab.id));
        let count = rows.len();
        let page = RecoveryPage {
            before,
            after,
            previous: before.is_some()
                && (previous && count == crate::recovery::PAGE_ENTRIES
                    || !previous && cursor.is_some()),
            next: after.is_some()
                && (!previous && count == crate::recovery::PAGE_ENTRIES
                    || previous && cursor.is_some()),
            rows: rows
                .iter()
                .map(|row| {
                    let mut label = format!("Scratch {}", row.order.saturating_add(1));
                    if let TabKind::Scratch { diagnostic, .. } = &row.kind
                        && !diagnostic.is_empty()
                    {
                        label.push_str(" — ");
                        label.push_str(diagnostic);
                    }
                    recovery::RecoveryRow { id: row.id, label }
                })
                .collect(),
        };
        shared.recovery_page = Some((generation, session, rows));
        self.event(Event::RecoveryPage(generation, Arc::new(page)));
        Ok(())
    }

    fn recovery_authority(&self, generation: u64, id: Id) -> Result<LoadAuthority, Error> {
        let (expected, session, rows) = self
            .shared
            .as_ref()
            .and_then(|shared| shared.recovery_page.as_ref())
            .ok_or(Error::StaleRevision)?;
        if *expected != generation || self.session_scope() != Some(*session) {
            return Err(Error::StaleRevision);
        }
        rows.iter()
            .find(|row| row.id == id)
            .map(|tab| LoadAuthority(TabAuthority::from(tab), content_of(tab)))
            .ok_or(Error::StaleRevision)
    }

    pub(in crate::editor) fn open_shared_retained(
        &mut self,
        generation: u64,
        id: Id,
    ) -> Result<(), Error> {
        let LoadAuthority(at, _) = self.recovery_authority(generation, id)?;
        let local = self.admit_tab(None)?;
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        let result = shared.profile.call(move |registry| {
            let row = registry.retained(at)?;
            let content =
                content_of(&row).ok_or_else(|| io::Error::other("Expected retained scratch"))?;
            let _pinned = registry.pin_scratch(at, content)?;
            transact_tab(registry, TabChange::RestoreRetained(at))
        });
        match result {
            Ok(row) => {
                shared.refresh_after_publication();
                self.configure_shared_row(local, row, true)?;
                self.switch_tab(local)
            }
            Err(error) => {
                self.remove_tab(local)?;
                Err(error.into())
            }
        }
    }

    pub(in crate::editor) fn discard_shared_retained(
        &mut self,
        generation: u64,
        id: Id,
    ) -> Result<(), Error> {
        let LoadAuthority(at, content) = self.recovery_authority(generation, id)?;
        let shared = self.shared.as_mut().ok_or(Error::Closed)?;
        shared.profile.call(move |registry| {
            transact(registry, Change::Tab(TabChange::Remove { at, content }))
        })?;
        shared.refresh_after_publication();
        self.list_shared_recovery(generation, None, false)
    }
}
