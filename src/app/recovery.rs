//! Bounded recovery-list state and keyboard/mouse commands.

use super::*;
use crate::editor::RecoveryPage;

/// One catalog page with stable identity and a request generation for stale-reply rejection.
#[derive(Clone, Debug)]
pub(crate) struct Dialog {
    pub(crate) generation: u64,
    pub(crate) revision: u64,
    pub(crate) page: Arc<RecoveryPage>,
    pub(crate) highlight: usize,
    pub(crate) loading: bool,
}

impl AppState {
    pub(super) fn open_recovery(&mut self) -> Option<Intent> {
        self.opener = self.focus;
        self.picker_generation = self.picker_generation.wrapping_add(1);
        let generation = self.picker_generation;
        self.modal = Some(Modal::Recovery(Box::new(Dialog {
            generation,
            revision: 0,
            page: Arc::new(RecoveryPage::default()),
            highlight: 0,
            loading: true,
        })));
        self.focus = Some(Control::RecoveryList);
        self.capture = None;
        self.dirty = true;
        Some(Intent::Editor(Action::RecoveryPage {
            generation,
            cursor: None,
            previous: false,
        }))
    }

    pub(super) fn recovery_command(
        &mut self,
        command: Command,
        layout: &LayoutSnapshot,
    ) -> Option<Intent> {
        layout.overlay?;
        if let Some(Modal::DiscardRecovery(dialog, scratch)) = &self.modal {
            match command {
                Command::Tab | Command::FocusNext | Command::FocusPrevious => {
                    self.focus = layout.next(self.focus, command == Command::FocusPrevious);
                    self.dirty = true;
                }
                Command::Activate | Command::Newline => {
                    let (dialog, scratch) = (dialog.clone(), *scratch);
                    if self.focus == Some(Control::ConfirmDiscard) {
                        let generation = dialog.generation;
                        self.modal = Some(Modal::Recovery(dialog));
                        self.focus = Some(Control::RecoveryList);
                        self.dirty = true;
                        return Some(Intent::Editor(Action::DiscardRetained {
                            generation,
                            scratch,
                        }));
                    }
                    self.modal = Some(Modal::Recovery(dialog));
                    self.focus = Some(Control::RecoveryList);
                    self.dirty = true;
                }
                _ => {}
            }
            return None;
        }
        let Some(Modal::Recovery(dialog)) = &mut self.modal else {
            return None;
        };
        let requested = match command {
            Command::RecoveryPrevious => Some(Control::RecoveryPrevious),
            Command::RecoveryNext => Some(Control::RecoveryNext),
            Command::RecoveryOpen | Command::SelectRow => Some(Control::RecoveryList),
            Command::RecoveryDiscard => Some(Control::RecoveryDiscard),
            Command::RecoveryRetry => Some(Control::RecoveryRetry),
            _ => None,
        };
        if requested.is_some_and(|target| {
            !layout.contains(target)
                || matches!(command, Command::RecoveryDiscard | Command::RecoveryRetry)
                    && self.focus != Some(target)
        }) {
            return None;
        }
        match command {
            Command::Tab | Command::FocusNext | Command::FocusPrevious => {
                self.focus = layout.next(self.focus, command == Command::FocusPrevious);
                self.dirty = true;
            }
            Command::Move(movement, _) if !dialog.loading => {
                let rows = layout.list_rows().max(1) as isize;
                let delta = match movement {
                    Movement::Up => -1,
                    Movement::Down => 1,
                    Movement::PageUp => -rows,
                    Movement::PageDown => rows,
                    _ => return None,
                };
                dialog.highlight = dialog
                    .highlight
                    .saturating_add_signed(delta)
                    .min(dialog.page.rows.len().saturating_sub(1));
                dialog.revision = dialog.revision.wrapping_add(1);
                self.focus = Some(Control::RecoveryList);
                self.dirty = true;
            }
            Command::Activate
            | Command::Newline
            | Command::SelectRow
            | Command::RecoveryPrevious
            | Command::RecoveryNext
            | Command::RecoveryOpen
            | Command::RecoveryDiscard
            | Command::RecoveryRetry => {
                if requested.or(self.focus) == Some(Control::PathCancel) {
                    return self.command(Command::Cancel, layout);
                }
                if dialog.loading {
                    return None;
                }
                match requested.or(self.focus) {
                    Some(Control::RecoveryPrevious | Control::RecoveryNext) => {
                        let previous = requested.or(self.focus) == Some(Control::RecoveryPrevious);
                        if previous && !dialog.page.previous || !previous && !dialog.page.next {
                            return None;
                        }
                        let cursor = if previous {
                            dialog.page.before
                        } else {
                            dialog.page.after
                        };
                        self.picker_generation = self.picker_generation.wrapping_add(1);
                        dialog.generation = self.picker_generation;
                        dialog.revision = dialog.revision.wrapping_add(1);
                        dialog.loading = true;
                        dialog.highlight = 0;
                        self.capture = None;
                        self.dirty = true;
                        return Some(Intent::Editor(Action::RecoveryPage {
                            generation: dialog.generation,
                            cursor,
                            previous,
                        }));
                    }
                    Some(
                        Control::RecoveryList | Control::RecoveryOpen | Control::RecoveryRetry,
                    ) => {
                        let scratch = dialog.page.rows.get(dialog.highlight)?.id;
                        let generation = dialog.generation;
                        self.modal = None;
                        return self.tab_change(Action::OpenRetained {
                            generation,
                            scratch,
                        });
                    }
                    Some(Control::RecoveryDiscard) => {
                        let scratch = dialog.page.rows.get(dialog.highlight)?.id;
                        self.modal = Some(Modal::DiscardRecovery(dialog.clone(), scratch));
                        self.focus = Some(Control::ConfirmCancel);
                        self.capture = None;
                        self.dirty = true;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::RecoveryRow;
    use ratatui::layout::Rect;

    /// A failure dismissing Close also revokes the coordinator's removal intention.
    #[test]
    fn unrelated_failure_revokes_pending_close() {
        let mut app = AppState::new();
        app.expect_guard(17);
        assert!(matches!(
            app.event(Event::Failure("view I/O failed".into())),
            Some(Intent::Editor(Action::CancelGuard))
        ));
        assert!(
            app.event(Event::Proceed(17, After::Close(TabId(1))))
                .is_none()
        );
    }

    /// A late list reply cannot change another page or reopen a dismissed dialog.
    #[test]
    fn stale_recovery_reply_never_replaces_current_page() {
        let mut app = AppState::new();
        app.open_recovery();
        let generation = app.picker_generation;
        let page = Arc::new(RecoveryPage {
            rows: vec![RecoveryRow {
                id: crate::recovery::Id::fresh().unwrap(),
                label: "retained fixture".into(),
            }]
            .into(),
            ..RecoveryPage::default()
        });
        app.event(Event::RecoveryPage(generation + 1, page.clone()));
        assert!(matches!(&app.modal, Some(Modal::Recovery(dialog)) if dialog.page.rows.is_empty()));
        app.event(Event::RecoveryPage(generation, page.clone()));
        assert!(matches!(&app.modal, Some(Modal::Recovery(dialog)) if dialog.page.rows.len() == 1));
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 40, 8), &app, 1);
        app.command(Command::Cancel, &layout);
        app.event(Event::RecoveryPage(generation, page));
        assert!(app.modal.is_none());
    }

    /// Cancel is the safe default, and a resize cannot make a hidden Discard actionable.
    #[test]
    fn recovery_discard_defaults_cancel_and_requires_visible_controls() {
        let mut app = AppState::new();
        app.open_recovery();
        let generation = app.picker_generation;
        app.event(Event::RecoveryPage(
            generation,
            Arc::new(RecoveryPage {
                rows: vec![RecoveryRow {
                    id: crate::recovery::Id::fresh().unwrap(),
                    label: "fixture".into(),
                }]
                .into(),
                ..RecoveryPage::default()
            }),
        ));
        app.focus = Some(Control::RecoveryDiscard);
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 40, 8), &app, 1);
        app.command(Command::Activate, &layout);
        assert_eq!(app.focus, Some(Control::ConfirmCancel));
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 40, 8), &app, 2);
        assert!(app.command(Command::Activate, &layout).is_none());
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
        app.focus = Some(Control::RecoveryDiscard);
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 40, 8), &app, 3);
        app.command(Command::Activate, &layout);
        app.focus = Some(Control::ConfirmDiscard);
        let small = LayoutSnapshot::for_app(Rect::new(0, 0, 20, 4), &app, 4);
        assert!(app.command(Command::Activate, &small).is_none());
        assert!(matches!(app.modal, Some(Modal::DiscardRecovery(..))));
    }

    /// Open the recovery list at 80x24 with `rows` retained scratches.
    fn listed(
        rows: usize,
        page: impl FnOnce(&mut RecoveryPage),
    ) -> (AppState, Vec<crate::recovery::Id>) {
        let mut app = AppState::new();
        app.open_recovery();
        let ids: Vec<_> = (0..rows)
            .map(|_| crate::recovery::Id::fresh().unwrap())
            .collect();
        let mut listed = RecoveryPage {
            rows: ids
                .iter()
                .enumerate()
                .map(|(index, &id)| RecoveryRow {
                    id,
                    label: format!("Scratch {}", index + 1),
                })
                .collect::<Vec<_>>()
                .into(),
            ..RecoveryPage::default()
        };
        page(&mut listed);
        app.event(Event::RecoveryPage(app.picker_generation, Arc::new(listed)));
        (app, ids)
    }

    /// A click on a scratch, or on the arrow to another page, chooses what the
    /// buttons below are for. The second click of a double-click presses none of
    /// them, also when it is a cell off.
    #[test]
    fn a_double_click_on_a_scratch_presses_no_button() {
        use crate::app::clicks::tests::spared_buttons;
        let area = Rect::new(0, 0, 40, 8);
        let mut spared = Vec::new();
        for paged in [false, true] {
            let start = || {
                let more = |page: &mut RecoveryPage| (page.previous, page.next) = (paged, paged);
                listed(9, more).0
            };
            spared.extend(spared_buttons(area, start, |app, intent| {
                if let Some(Intent::Editor(Action::RecoveryPage { generation, .. })) = intent {
                    let Some(Modal::Recovery(dialog)) = &app.modal else {
                        panic!("the list closed");
                    };
                    app.event(Event::RecoveryPage(generation, dialog.page.clone()));
                }
            }));
        }
        for button in [
            Control::RecoveryOpen,
            Control::RecoveryRetry,
            Control::RecoveryDiscard,
        ] {
            let beside = |pair: &_| matches!(pair, (Control::RecoveryRow(_), is) if *is == button);
            assert!(spared.iter().any(beside), "{button:?}");
        }
        assert!(spared.contains(&(Control::RecoveryPrevious, Control::RecoveryOpen)));
        assert!(spared.contains(&(Control::RecoveryNext, Control::RecoveryRetry)));
    }

    fn wide(app: &AppState, generation: u64) -> LayoutSnapshot {
        LayoutSnapshot::for_app(Rect::new(0, 0, 80, 24), app, generation)
    }

    fn highlight(app: &AppState) -> usize {
        match &app.modal {
            Some(Modal::Recovery(dialog)) => dialog.highlight,
            _ => panic!("recovery list is not open"),
        }
    }

    /// Arrow and page keys move the highlight within the listed rows only,
    /// and nothing moves or opens while a page is loading.
    #[test]
    fn keyboard_moves_highlight_within_page_and_waits_while_loading() {
        let (mut app, ids) = listed(3, |_| {});
        let layout = wide(&app, 1);
        app.command(Command::Move(Movement::Down, false), &layout);
        assert_eq!(highlight(&app), 1);
        app.command(Command::Move(Movement::PageDown, false), &layout);
        assert_eq!(highlight(&app), 2, "clamped to the last row");
        app.command(Command::Move(Movement::Up, false), &layout);
        app.command(Command::Move(Movement::PageUp, false), &layout);
        assert_eq!(highlight(&app), 0, "clamped to the first row");
        assert!(
            app.command(Command::Move(Movement::End, false), &layout)
                .is_none()
        );
        assert_eq!(highlight(&app), 0);

        app.command(Command::Move(Movement::Down, false), &layout);
        let Some(Intent::Editor(Action::OpenRetained {
            generation,
            scratch,
        })) = app.command(Command::RecoveryOpen, &layout)
        else {
            panic!("Open must restore the highlighted scratch");
        };
        assert_eq!((generation, scratch), (app.picker_generation, ids[1]));
        assert!(app.modal.is_none());
        assert_eq!(app.focus, Some(Control::Content));

        let mut app = AppState::new();
        app.open_recovery();
        let layout = wide(&app, 1);
        assert!(
            app.command(Command::Move(Movement::Down, false), &layout)
                .is_none()
        );
        assert!(app.command(Command::RecoveryOpen, &layout).is_none());
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
    }

    /// Next and Previous request the adjacent page from the page's cursors with
    /// a fresh generation, and do nothing when there is no such page.
    #[test]
    fn paging_requests_adjacent_pages_only_when_available() {
        let (mut app, ids) = listed(2, |_| {});
        let layout = wide(&app, 1);
        let generation = app.picker_generation;
        assert!(app.command(Command::RecoveryNext, &layout).is_none());
        assert!(app.command(Command::RecoveryPrevious, &layout).is_none());
        assert_eq!(app.picker_generation, generation);

        let before = (1, ids[0]);
        let after = (2, ids[1]);
        let (mut app, _) = listed(2, |page| {
            page.before = Some(before);
            page.after = Some(after);
            page.previous = true;
            page.next = true;
        });
        let layout = wide(&app, 1);
        app.command(Command::Move(Movement::Down, false), &layout);
        let Some(Intent::Editor(Action::RecoveryPage {
            generation,
            cursor,
            previous,
        })) = app.command(Command::RecoveryNext, &layout)
        else {
            panic!("Next must request a page");
        };
        assert_eq!((cursor, previous), (Some(after), false));
        assert_eq!(generation, app.picker_generation);
        assert!(matches!(&app.modal, Some(Modal::Recovery(dialog))
            if dialog.loading && dialog.highlight == 0 && dialog.generation == generation));
        // While the next page loads, paging again is ignored.
        assert!(app.command(Command::RecoveryPrevious, &layout).is_none());
    }

    /// Discard asks first; confirming sends the discard for the highlighted
    /// scratch and returns to the list, and cancelling sends nothing.
    #[test]
    fn discard_confirmation_targets_the_highlighted_scratch() {
        let (mut app, ids) = listed(2, |_| {});
        let layout = wide(&app, 1);
        app.command(Command::Move(Movement::Down, false), &layout);
        app.focus = Some(Control::RecoveryDiscard);
        assert!(app.command(Command::Activate, &layout).is_none());
        assert!(matches!(app.modal, Some(Modal::DiscardRecovery(_, id)) if id == ids[1]));
        let confirm = wide(&app, 2);
        app.command(Command::FocusNext, &confirm);
        assert_ne!(app.focus, Some(Control::ConfirmCancel));
        app.focus = Some(Control::ConfirmCancel);
        assert!(app.command(Command::Activate, &confirm).is_none());
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
        assert_eq!(app.focus, Some(Control::RecoveryList));

        app.focus = Some(Control::RecoveryDiscard);
        let layout = wide(&app, 3);
        app.command(Command::Activate, &layout);
        app.focus = Some(Control::ConfirmDiscard);
        let confirm = wide(&app, 4);
        let generation = app.picker_generation;
        assert!(matches!(
            app.command(Command::Activate, &confirm),
            Some(Intent::Editor(Action::DiscardRetained { generation: g, scratch }))
                if g == generation && scratch == ids[1]
        ));
        assert!(matches!(app.modal, Some(Modal::Recovery(_))));
        assert_eq!(app.focus, Some(Control::RecoveryList));
    }

    /// Retrying a failed Close must not turn it into a session Quit.
    #[test]
    fn failed_close_retry_preserves_requested_operation() {
        let mut app = AppState::new();
        app.event(Event::PersistenceFailed(
            TabId(2),
            After::Close(TabId(2)),
            "removal failed".into(),
        ));
        app.focus = Some(Control::RecoveryErrorRetry);
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 40, 8), &app, 1);
        assert!(matches!(
            app.command(Command::Activate, &layout),
            Some(Intent::Editor(Action::Guard(After::Close(TabId(2)))))
        ));
    }

    /// Saving after an inactive scratch's persistence failure targets that scratch, not the active tab.
    #[test]
    fn persistence_failure_export_retains_its_original_tab() {
        let mut app = AppState::new();
        app.screen.tab = Some(TabId(1));
        app.help = true;
        app.event(Event::PersistenceFailed(
            TabId(2),
            After::Quit,
            "disk unavailable".into(),
        ));
        assert!(!app.help, "a late persistence error owns the entire dialog");
        assert_eq!(app.focus, Some(Control::RecoveryErrorCancel));
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 40, 8), &app, 1);
        app.command(Command::SaveAs, &layout);
        assert!(matches!(app.modal, Some(Modal::Open(_))));
        assert_eq!(app.path_tab, Some(TabId(2)));
    }

    /// Retry refresh is reachable by keyboard from details at minimum geometry.
    #[test]
    fn details_retry_uses_the_named_tab() {
        let mut app = AppState::new();
        app.screen.tab = Some(TabId(7));
        app.screen.path = Some(PathBuf::from("/fixture"));
        app.modal = Some(Modal::Details("fixture".into(), None));
        app.focus = Some(Control::DetailsClose);
        let layout = LayoutSnapshot::for_app(Rect::new(0, 0, 40, 8), &app, 1);
        app.command(Command::Tab, &layout);
        assert_eq!(app.focus, Some(Control::RetryRefresh));
        assert!(matches!(
            app.command(Command::Activate, &layout),
            Some(Intent::Editor(Action::RetryRefresh(TabId(7))))
        ));
    }

    /// The screen text of `app` drawn at 80x24, one string per row.
    fn screen(app: &AppState) -> Vec<String> {
        let layout = wide(app, 9);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| crate::ui::render(frame, app, &layout))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..24)
            .map(|y| (0..80).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    }

    fn shows(app: &AppState, text: &str) -> bool {
        screen(app).iter().any(|row| row.contains(text))
    }

    /// The Recovery list draws its title, loading and empty text and the
    /// highlight marker; the Discard confirmation names the highlighted
    /// scratch, the one it removes.
    #[test]
    fn recovery_list_and_discard_confirmation_name_the_right_scratch() {
        let mut app = AppState::new();
        app.open_recovery();
        assert!(shows(&app, " Recovery — retained scratches "));
        assert!(shows(&app, "Loading retained scratches…"));
        let (app, _) = listed(0, |_| {});
        assert!(shows(&app, "No unloaded scratches on this page"));

        let (mut app, ids) = listed(3, |_| {});
        assert!(shows(&app, "> Scratch 1"));
        assert!(shows(&app, "  Scratch 2"));
        app.command(Command::Move(Movement::Down, false), &wide(&app, 1));
        assert!(shows(&app, "> Scratch 2"));
        assert!(!shows(&app, "> Scratch 1"));
        // The remapped Discard and Retry commands need their own control
        // focused, as Discard's button does.
        app.focus = Some(Control::RecoveryList);
        for command in [Command::RecoveryDiscard, Command::RecoveryRetry] {
            assert!(app.command(command, &wide(&app, 2)).is_none());
            assert!(matches!(app.modal, Some(Modal::Recovery(_))), "{command:?}");
        }
        app.focus = Some(Control::RecoveryDiscard);
        assert!(
            app.command(Command::RecoveryDiscard, &wide(&app, 3))
                .is_none()
        );
        assert!(matches!(app.modal, Some(Modal::DiscardRecovery(_, id)) if id == ids[1]));
        assert_eq!(app.focus, Some(Control::ConfirmCancel));
        let rows = screen(&app);
        assert!(
            rows.iter()
                .any(|row| row.contains(" Discard retained scratch? "))
        );
        let named = rows
            .iter()
            .position(|row| row.contains("Scratch 2"))
            .expect("named");
        assert!(
            rows[named + 1].contains("Permanently remove these retained contents?"),
            "{rows:#?}"
        );
        assert!(
            !rows
                .iter()
                .any(|row| row.contains("Scratch 1") || row.contains("Scratch 3"))
        );
    }
}
