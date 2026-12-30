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
            transact_tab_made(registry, TabChange::RestoreRetained(at))
        });
        match result {
            Ok((row, unconfirmed)) => {
                shared.refresh_after_publication();
                self.configure_shared_row(local, row, true)?;
                self.tell_unconfirmed("Opened the scratch", unconfirmed);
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
        let (_, unconfirmed) = shared.profile.call(move |registry| {
            let change = Change::Tab(TabChange::Remove {
                at,
                content,
                kept: Vec::new(),
            });
            transact_made(registry, Id::fresh()?, change)
        })?;
        shared.refresh_after_publication();
        // The list reads the catalog, which confirms the change. When it fails,
        // the scratch is gone all the same.
        self.list_shared_recovery(generation, None, false)
            .map_err(|error| {
                const DONE: &str = "Discarded the scratch";
                let text = match unconfirmed {
                    Some(open) => unconfirmed_text(DONE, &open),
                    None => format!("{DONE}. The list could not be read: {error}"),
                };
                io::Error::other(text).into()
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::IoPoint;
    use crate::{
        editor::shared::closing::tests::{profile, window},
        recovery::catalog::registry::Registry,
    };
    use std::sync::mpsc::Receiver;

    /// Add a scratch to `session` in the shared catalog and retain it as overflow.
    fn retained_scratch(options: &crate::recovery::Options, session: Id, diagnostic: &str) -> Id {
        let mut registry = Registry::open(options.clone()).unwrap();
        let object = registry
            .writer()
            .prepare(None, &Cancellation::default())
            .unwrap();
        let row = transact_tab(
            &mut registry,
            TabChange::Add {
                session,
                id: Id::fresh().unwrap(),
                kind: NewTab::Scratch(object, SavedView::default()),
            },
        )
        .unwrap();
        drop(registry);
        crate::recovery::catalog::retain_for_test(options, row.id, diagnostic);
        row.id
    }

    /// The last recovery page published for `generation`.
    fn page(inbox: &Receiver<Event>, generation: u64) -> Arc<RecoveryPage> {
        inbox
            .try_iter()
            .filter_map(|event| match event {
                Event::RecoveryPage(seen, page) if seen == generation => Some(page),
                _ => None,
            })
            .last()
            .expect("a recovery page")
    }

    /// Listing labels overflow scratches by order and diagnostic and shows no
    /// paging controls for a single short page.
    #[test]
    fn listing_labels_retained_scratches_with_their_diagnostic() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let session = local.session_scope().unwrap();
        let plain = retained_scratch(&options, session, "");
        let broken = retained_scratch(&options, session, "Scratch object is missing");

        local.list_shared_recovery(7, None, false).unwrap();
        let listed = page(&inbox, 7);
        let rows: Vec<_> = listed
            .rows
            .iter()
            .map(|row| (row.id, row.label.as_str()))
            .collect();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|&(id, label)| id == plain
            && label.starts_with("Scratch ")
            && !label.contains(" — ")));
        assert!(rows.iter().any(|&(id, label)| id == broken
            && label.ends_with(" — Scratch object is missing")));
        assert!(!listed.previous && !listed.next);
        assert!(listed.before.is_some() && listed.after.is_some());
    }

    /// Opening a listed scratch restores it as the active tab and removes it
    /// from the overflow list; a stale page generation or unknown ID is refused.
    #[test]
    fn opening_requires_the_current_page_and_restores_the_scratch() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let session = local.session_scope().unwrap();
        let scratch = retained_scratch(&options, session, "");

        assert!(matches!(
            local.open_shared_retained(3, scratch),
            Err(Error::StaleRevision)
        ));
        local.list_shared_recovery(3, None, false).unwrap();
        page(&inbox, 3);
        assert!(matches!(
            local.open_shared_retained(4, scratch),
            Err(Error::StaleRevision)
        ));
        assert!(matches!(
            local.open_shared_retained(3, Id::fresh().unwrap()),
            Err(Error::StaleRevision)
        ));

        let tabs = local.tabs.len();
        local.open_shared_retained(3, scratch).unwrap();
        assert_eq!(local.tabs.len(), tabs + 1);
        assert_eq!(local.tab.screen.tab, local.tabs.last().map(|tab| tab.id));
        local.list_shared_recovery(5, None, false).unwrap();
        assert!(page(&inbox, 5).rows.is_empty());
    }

    /// Discarding a listed scratch removes it from the catalog and republishes
    /// the page for the same generation.
    #[test]
    fn discarding_removes_the_scratch_and_relists() {
        let root = tempfile::tempdir().unwrap();
        let options = profile(&root);
        let (mut local, inbox) = window(&options, true);
        let session = local.session_scope().unwrap();
        let kept = retained_scratch(&options, session, "");
        let dropped = retained_scratch(&options, session, "");

        local.list_shared_recovery(9, None, false).unwrap();
        assert_eq!(page(&inbox, 9).rows.len(), 2);
        assert!(matches!(
            local.discard_shared_retained(8, dropped),
            Err(Error::StaleRevision)
        ));
        local.discard_shared_retained(9, dropped).unwrap();
        let relisted = page(&inbox, 9);
        let ids: Vec<_> = relisted.rows.iter().map(|row| row.id).collect();
        assert_eq!(ids, [kept]);
    }

    /// What the disk does not confirm is made all the same: a scratch that is
    /// opened or discarded leaves the page. The user hears what is open then;
    /// the list that follows a discard has confirmed it.
    #[test]
    fn an_answer_that_stays_uncertain_is_made_and_reported() {
        use crate::editor::shared::tests::FailSync;
        let root = tempfile::tempdir().unwrap();
        let fail = Arc::new(FailSync::default());
        let options = crate::recovery::Options {
            faults: Some(fail.clone()),
            ..profile(&root)
        };
        let (mut local, inbox) = window(&options, true);
        let session = local.session_scope().unwrap();
        let opened = format!("Opened the scratch. {}", FailSync::OPEN);
        for (open, expected) in [(true, vec![opened]), (false, Vec::new())] {
            let scratch = retained_scratch(&options, session, "");
            local.list_shared_recovery(9, None, false).unwrap();
            assert_eq!(page(&inbox, 9).rows.len(), 1);
            let tabs = local.tabs.len();
            fail.arm();
            if open {
                local.open_shared_retained(9, scratch).unwrap();
                assert_eq!(local.tabs.len(), tabs + 1);
                assert_eq!(local.tab.screen.tab, local.tabs.last().map(|tab| tab.id));
                local.list_shared_recovery(9, None, false).unwrap();
            } else {
                local.discard_shared_retained(9, scratch).unwrap();
                assert_eq!(local.tabs.len(), tabs);
            }
            assert!(fail.is_over());
            let (mut told, mut left) = (Vec::new(), None);
            for event in inbox.try_iter() {
                match event {
                    Event::Notice(message) => told.push(message),
                    Event::RecoveryPage(9, page) => left = Some(page.rows.len()),
                    _ => {}
                }
            }
            assert_eq!(told, expected);
            assert_eq!(left, Some(0));
        }
    }

    /// The list that follows a discard fails, and would have confirmed it or had
    /// nothing to confirm. The user hears that the scratch is gone all the same.
    #[test]
    fn a_discard_is_told_when_the_list_after_it_fails() {
        use crate::editor::shared::tests::FailSync;

        /// Refuses to confirm a discard, or lets the next look after it fail.
        #[derive(Debug, Default)]
        struct FailList {
            sync: FailSync,
            armed: AtomicBool,
            published: AtomicBool,
        }

        impl crate::document::FaultInjector for FailList {
            fn check(&self, point: IoPoint) -> io::Result<()> {
                if point == IoPoint::Publish && self.armed.swap(false, Ordering::AcqRel) {
                    self.published.store(true, Ordering::Release);
                }
                if point == IoPoint::CatalogLook && self.published.swap(false, Ordering::AcqRel) {
                    return Err(io::Error::other("injected read failure"));
                }
                self.sync.check(point)
            }
        }

        let root = tempfile::tempdir().unwrap();
        let fail = Arc::new(FailList::default());
        let options = crate::recovery::Options {
            faults: Some(fail.clone()),
            ..profile(&root)
        };
        let (mut local, inbox) = window(&options, true);
        let session = local.session_scope().unwrap();
        let unread = "The list could not be read: injected read failure";
        for (confirmed, open) in [(false, FailSync::OPEN), (true, unread)] {
            let scratch = retained_scratch(&options, session, "");
            local.list_shared_recovery(9, None, false).unwrap();
            assert_eq!(page(&inbox, 9).rows.len(), 1);
            if confirmed {
                fail.armed.store(true, Ordering::Release);
            } else {
                fail.sync.arm();
                fail.sync.more.store(2, Ordering::Release);
            }
            let discard = Action::DiscardRetained {
                generation: 9,
                scratch,
            };
            assert_eq!(discard.subject(), Subject::Session);
            let told = local.action(discard).unwrap_err();
            assert!(fail.sync.is_over() && !fail.armed.load(Ordering::Acquire));
            assert_eq!(told.to_string(), format!("Discarded the scratch. {open}"));
            assert_eq!(inbox.try_iter().count(), 0, "it is told once");
            local.list_shared_recovery(9, None, false).unwrap();
            assert_eq!(page(&inbox, 9).rows.len(), 0);
        }
    }
}
