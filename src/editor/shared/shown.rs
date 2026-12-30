//! Which tab the window shows while some groups are collapsed.
//!
//! The active tab is never inside a collapsed group. Two kinds of code choose
//! it. An explicit request (a click, a search result, Open) simply activates
//! the tab it names, and [`Coordinator::settle_shown`], which runs after every
//! action and every poll, expands that tab's group. A fallback picks a tab
//! because the shown one went away; it chooses among the visible tabs only, so
//! it never expands a group. When no tab is visible the window shows none, and
//! `settle_shown` shows the first one as soon as there is one.

use super::*;
use crate::{editor::session::Tab, recovery::catalog::Placement};

impl Coordinator {
    /// The group of a tab that is collapsed in this window, if any.
    fn collapsed_group(&self, tab: &Tab) -> Option<Id> {
        let Placement::Group(id) = tab.shared.as_ref()?.row.placement else {
            return None;
        };
        let groups = self.shared.as_ref()?.groups.get(&tab.scope?)?;
        groups.is_collapsed(id).then_some(id)
    }

    /// Whether the viewed session shows the tab's heading in the strip, or
    /// would if there were room.
    pub(in crate::editor) fn visible(&self, tab: &Tab) -> bool {
        tab.scope == self.session_scope() && self.collapsed_group(tab).is_none()
    }

    /// The first visible tab of the viewed session, in display order.
    pub(in crate::editor) fn first_visible(&self) -> Option<TabId> {
        let mut tabs = self.tabs.iter();
        tabs.find(|tab| self.visible(tab)).map(|tab| tab.id)
    }

    /// The visible tab at `index` or after it, or else the nearest before it.
    pub(in crate::editor) fn visible_beside(&self, index: usize) -> Option<TabId> {
        let (before, after) = self.tabs.split_at(index);
        after
            .iter()
            .find(|tab| self.visible(tab))
            .or_else(|| before.iter().rfind(|tab| self.visible(tab)))
            .map(|tab| tab.id)
    }

    /// The viewed session's tabs that will be visible once the window has
    /// followed `view`.
    pub(super) fn visible_after(&self, view: &CatalogView) -> Vec<TabId> {
        let own = self
            .shared
            .as_ref()
            .and_then(|shared| shared.groups.get(&view.session.id));
        let collapsed = |id: Id| {
            let saved = || view.groups.iter().find(|group| group.id == id);
            own.and_then(|groups| groups.collapsed(id))
                .or_else(|| saved().map(|group| group.collapsed))
                .unwrap_or(false)
        };
        let rows: HashMap<Id, &CatalogTab> = view.tabs.iter().map(|row| (row.id, row)).collect();
        let visible = |tab: &&Tab| {
            let row = tab.shared.as_ref().map(|tab| &tab.row);
            let row = row.map(|row| rows.get(&row.id).copied().unwrap_or(row));
            tab.scope == Some(view.session.id)
                && !matches!(row.map(|row| row.placement), Some(Placement::Group(id)) if collapsed(id))
        };
        let tabs = self.tabs.iter().filter(visible);
        tabs.map(|tab| tab.id).collect()
    }

    /// Park the active tab, as a tab switch does, and show none.
    pub(in crate::editor) fn show_nothing(&mut self) {
        let empty = self.nothing_shown();
        self.set_active(empty);
    }

    /// The state of a window that shows no tab.
    pub(in crate::editor) fn nothing_shown(&self) -> TabState {
        let mut empty = TabState::default();
        empty.screen.loading = false;
        empty.idle = self.idle_message();
        empty.screen.report_routine(empty.idle.clone());
        empty
    }

    /// What the status row says while no tab is shown.
    fn idle_message(&self) -> String {
        let scope = self.session_scope();
        let mut hidden = self.tabs.iter().filter(|tab| tab.scope == scope);
        let Some(first) = hidden.next() else {
            return "No open tabs".into();
        };
        let group = self.collapsed_group(first);
        let one = hidden.clone().all(|tab| self.collapsed_group(tab) == group);
        let count = match 1 + hidden.count() {
            1 => "1 tab".into(),
            count => format!("{} tabs", crate::text::grouped(count as u64)),
        };
        match (group, scope) {
            (Some(group), Some(session)) if one => {
                format!("{} collapsed · {count}", self.group_name(session, group))
            }
            _ => format!("{count} in collapsed groups"),
        }
    }

    /// Collapse or expand a group from its chip or by command.
    ///
    /// Collapsing the active tab's group shows the next visible tab after the
    /// group, or else the nearest one before it, or else none. Nothing else
    /// changes which tab is shown: expanding only shows the group's headings.
    /// While no tab is shown, `settle_shown` then shows the group's first one.
    /// The caller lays the active tab out again.
    pub(in crate::editor) fn collapse_group(
        &mut self,
        session: Id,
        id: Id,
        collapsed: bool,
    ) -> Result<(), Error> {
        let Some(groups) = self
            .shared
            .as_mut()
            .and_then(|shared| shared.groups.get_mut(&session))
        else {
            return Ok(());
        };
        if !groups.collapse(id, collapsed) || self.session_scope() != Some(session) {
            return Ok(());
        }
        let active = self.tabs.iter().position(|tab| {
            Some(tab.id) == self.tab.screen.tab && self.collapsed_group(tab) == Some(id)
        });
        let Some(active) = active else {
            return Ok(());
        };
        self.search.leave_match();
        match self.visible_beside(active) {
            Some(next) => self.switch_tab(next),
            None => {
                self.show_nothing();
                Ok(())
            }
        }
    }

    /// Bring the shown tab and the collapsed groups back in line after an
    /// action or a poll: expand the active tab's group, or show the first
    /// visible tab when none is shown. Returns whether anything changed.
    pub(in crate::editor) fn settle_shown(&mut self) -> Result<bool, Error> {
        if let Some(active) = self.tab.screen.tab {
            let tab = self.tabs.with_id(active);
            let Some((session, group)) =
                tab.and_then(|tab| Some((tab.scope?, self.collapsed_group(tab)?)))
            else {
                return Ok(false);
            };
            let shared = self.shared.as_mut().expect("a group has a profile");
            if let Some(groups) = shared.groups.get_mut(&session) {
                groups.collapse(group, false);
            }
            return Ok(true);
        }
        if self.session_scope().is_none() {
            return Ok(false);
        }
        if let Some(first) = self.first_visible() {
            self.switch_tab(first)?;
            return Ok(true);
        }
        // Tabs may have come, gone or moved inside the collapsed groups.
        let idle = self.idle_message();
        if self.tab.idle == idle {
            return Ok(false);
        }
        if self.tab.screen.message == self.tab.idle {
            self.tab.screen.report_routine(idle.clone());
        }
        self.tab.idle = idle;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        command::{Command, Movement},
        editor::{
            search::{Operation, SearchRequest},
            shared::{
                placement::tests::{
                    collapse, collapsed, group, new_group, open, options, pin, place, quit, shown,
                    tab, told,
                },
                tests::{settle, window},
            },
            tests::{contents, saved},
        },
        recovery::catalog::registry::{PlaceTo, Section},
        search::Query,
    };
    use std::{
        fs,
        path::Path,
        sync::mpsc::{Receiver, sync_channel},
    };

    /// A window with a file open for each letter of `names`, the last active.
    fn files(root: &tempfile::TempDir, names: &str) -> Coordinator {
        let mut local = window(&options(root));
        open(&mut local, root, names);
        local
    }

    /// The label of the tab that the window shows, or `-` for none.
    fn active(local: &Coordinator) -> &str {
        let tab = local
            .tabs
            .iter()
            .find(|tab| Some(tab.id) == local.tab.screen.tab);
        tab.map_or("-", |tab| &tab.label)
    }

    /// How many tabs the viewed session has here.
    fn count(local: &Coordinator) -> usize {
        let scope = local.session_scope();
        local.tabs.iter().filter(|tab| tab.scope == scope).count()
    }

    fn switch(local: &mut Coordinator, label: &str) {
        let tab = tab(local, label);
        local.action(Action::Switch(tab)).unwrap();
    }

    fn close(local: &mut Coordinator, label: &str) {
        let tab = tab(local, label);
        local.action(Action::RemoveTab(tab)).unwrap();
    }

    fn inbox(local: &mut Coordinator) -> Receiver<Event> {
        let (events, inbox) = sync_channel(256);
        local.events = events;
        inbox
    }

    /// Poll until an event answers `found`.
    fn wait<T>(
        local: &mut Coordinator,
        inbox: &Receiver<Event>,
        mut found: impl FnMut(Event) -> Option<T>,
    ) -> T {
        let mut answer = None;
        settle(local, |_| {
            answer = inbox.try_iter().find_map(&mut found);
            answer.is_some()
        });
        answer.unwrap()
    }

    /// Poll several times: long enough to follow a change made elsewhere.
    fn poll(local: &mut Coordinator) {
        for _ in 0..5 {
            local.shared.as_mut().unwrap().due = Instant::now();
            local.poll_background();
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// C7: collapsing a group without the active tab hides its tabs and
    /// changes nothing else. With it, the window shows the next visible tab,
    /// or else the nearest one before the group, or else none.
    #[test]
    fn collapsing_the_active_group_shows_the_nearest_visible_tab() {
        let root = tempfile::tempdir().unwrap();
        let mut local = files(&root, "abcdefg");
        pin(&mut local, "g");
        let one = new_group(&mut local, "ab", "One");
        let two = new_group(&mut local, "cd", "Two");
        let three = new_group(&mut local, "e", "Three");
        assert_eq!(shown(&mut local), "*g One:a One:b Two:c Two:d Three:e f");

        switch(&mut local, "f");
        collapse(&mut local, three, true);
        assert_eq!(active(&local), "f");
        switch(&mut local, "c");
        collapse(&mut local, two, true);
        assert_eq!(active(&local), "f", "past the collapsed group after it");
        close(&mut local, "f");
        assert_eq!(active(&local), "b", "nothing visible after it");
        collapse(&mut local, one, true);
        assert_eq!(active(&local), "g");
        assert_eq!(collapsed(&local), [true; 3]);
        assert_eq!(shown(&mut local), "*g One:a One:b Two:c Two:d Three:e");
        close(&mut local, "g");
        assert_eq!(active(&local), "-");
        assert_eq!(collapsed(&local), [true; 3], "a fallback expands nothing");
    }

    /// C7, C8: a tab hidden by its group keeps its caret, selection, undo
    /// history and unsaved text. Expanding the group does not bring it back.
    #[test]
    fn a_collapsed_tab_keeps_its_state() {
        for names in ["abc", "ab"] {
            let root = tempfile::tempdir().unwrap();
            let mut local = files(&root, names);
            let docs = new_group(&mut local, "ab", "Docs");
            switch(&mut local, "b");
            local.action(Action::Insert("new ".into())).unwrap();
            let select = Command::Move(Movement::Left, true);
            local.action(Action::Command(select)).unwrap();
            let position = local.tab.screen.position;
            assert_ne!(position.caret, position.anchor);

            collapse(&mut local, docs, true);
            assert_eq!(active(&local), if names == "abc" { "c" } else { "-" });
            poll(&mut local);
            collapse(&mut local, docs, false);
            assert_eq!(active(&local), if names == "abc" { "c" } else { "a" });
            assert_eq!(collapsed(&local), [false]);
            switch(&mut local, "b");
            assert_eq!(contents(&mut local), "new b\n");
            assert_eq!(local.tab.screen.position, position);
            assert!(local.tab.screen.modified);
            local.action(Action::Command(Command::Undo)).unwrap();
            assert_eq!(contents(&mut local), "b\n");
        }
    }

    /// C8: expanding a group changes nothing about the tab that is shown,
    /// wherever that tab sits.
    #[test]
    fn expanding_keeps_the_shown_tab() {
        let root = tempfile::tempdir().unwrap();
        let mut local = files(&root, "abcd");
        let docs = new_group(&mut local, "ab", "Docs");
        switch(&mut local, "d");
        let lines = "line\n".repeat(80);
        let insert = Action::Insert(format!("{lines}new "));
        local.action(insert).unwrap();
        let select = Command::Move(Movement::Left, true);
        local.action(Action::Command(select)).unwrap();
        let sits: [fn(&mut Coordinator); 3] = [
            |_| {},
            |local| pin(local, "d"),
            |local| {
                pin(local, "d");
                new_group(local, "d", "Own");
            },
        ];
        for sit in sits {
            sit(&mut local);
            collapse(&mut local, docs, true);
            let state = |local: &Coordinator| {
                let screen = &local.tab.screen;
                assert!(!screen.loading);
                let view = screen.view.as_ref().unwrap();
                assert!(view.top > 0, "scrolled to the caret");
                let seen = (screen.position, screen.modified, screen.message.clone());
                (screen.tab, screen.document, view.top, view.left, seen)
            };
            let before = state(&local);
            assert_eq!(active(&local), "d");
            collapse(&mut local, docs, false);
            assert_eq!(state(&local), before);
            poll(&mut local);
            assert_eq!(state(&local), before);
            assert!(!collapsed(&local).contains(&true));
        }
        assert_eq!(contents(&mut local), format!("{lines}new d\n"));
    }

    /// C8: with no tab shown, expanding a group shows its first tab.
    #[test]
    fn expanding_shows_a_tab_when_none_is_shown() {
        let root = tempfile::tempdir().unwrap();
        let mut local = files(&root, "abcd");
        let one = new_group(&mut local, "ab", "One");
        let two = new_group(&mut local, "cd", "Two");
        for group in [one, two] {
            collapse(&mut local, group, true);
        }
        assert_eq!(active(&local), "-");
        collapse(&mut local, two, false);
        assert_eq!(active(&local), "c");
        assert_eq!(collapsed(&local), [true, false]);
        collapse(&mut local, one, false);
        assert_eq!(active(&local), "c");
    }

    /// C8: Find's current match stays as long as its tab is shown.
    #[test]
    fn a_match_stays_while_its_tab_is_shown() {
        let root = tempfile::tempdir().unwrap();
        let mut local = files(&root, "abc");
        let docs = new_group(&mut local, "a", "Docs");
        let own = new_group(&mut local, "b", "Own");
        local.action(Action::Search(find(Operation::Next))).unwrap();
        settle(&mut local, |local| {
            active(local) == "b" && !local.search.busy()
        });
        for hide in [true, false] {
            collapse(&mut local, docs, hide);
            assert!(local.search.status.current.is_some());
        }
        collapse(&mut local, own, true);
        assert_eq!(active(&local), "c");
        assert!(local.search.status.current.is_none());
    }

    /// C9: a click or Enter on a tab, and Open or the folder panel on a file
    /// that is already open, expand the tab's group.
    #[test]
    fn switching_and_opening_expand_the_group() {
        let root = tempfile::tempdir().unwrap();
        let mut local = files(&root, "abc");
        let docs = new_group(&mut local, "ab", "Docs");
        let hidden = tab(&local, "b");
        for action in [Action::Switch(hidden), Action::Open(root.path().join("b"))] {
            switch(&mut local, "c");
            collapse(&mut local, docs, true);
            local.action(action).unwrap();
            assert_eq!(active(&local), "b");
            assert_eq!(collapsed(&local), [false]);
        }
    }

    fn find(operation: Operation) -> SearchRequest {
        SearchRequest {
            replacement_scope: None,
            navigation: None,
            query: Query {
                literal: "b".into(),
                ..Query::default()
            },
            replacement: String::new(),
            all: true,
            operation,
            browse: true,
            expected: None,
            folder: None,
            count: None,
        }
    }

    /// C9: Previous and Next match expand the group of the tab they move to.
    #[test]
    fn a_search_result_expands_the_group() {
        for operation in [Operation::Next, Operation::Previous] {
            let root = tempfile::tempdir().unwrap();
            let mut local = files(&root, "abc");
            let docs = new_group(&mut local, "ab", "Docs");
            switch(&mut local, "c");
            collapse(&mut local, docs, true);
            local.action(Action::Search(find(operation))).unwrap();
            settle(&mut local, |local| {
                active(local) == "b" && !local.search.busy()
            });
            assert_eq!(collapsed(&local), [false]);
        }
    }

    /// Stage 08: a search across tabs goes through them in display order, not
    /// in the order they were opened in. The matches are listed in that order.
    #[test]
    fn a_search_follows_the_display_order() {
        let root = tempfile::tempdir().unwrap();
        let mut local = window(&options(&root));
        for name in ["a", "b", "c", "d", "e"] {
            let path = root.path().join(name);
            fs::write(&path, "b\n").unwrap();
            local.open_and_switch(&path).unwrap();
        }
        crate::editor::shared::placement::tests::load_all(&mut local);
        pin(&mut local, "e");
        let docs = new_group(&mut local, "bd", "Docs");
        assert_eq!(shown(&mut local), "*e Docs:b Docs:d a c");
        for (operation, order) in [
            (Operation::Next, ["b", "d", "a", "c", "e"]),
            (Operation::Previous, ["c", "a", "d", "b", "e"]),
        ] {
            switch(&mut local, "e");
            collapse(&mut local, docs, true);
            // Past the match in `e` itself, in either direction.
            local.action(Action::Search(find(operation))).unwrap();
            settle(&mut local, |local| !local.search.busy());
            let mut visited = vec![active(&local).to_owned()];
            for _ in 0..5 {
                local.action(Action::Search(find(operation))).unwrap();
                settle(&mut local, |local| !local.search.busy());
                visited.push(active(&local).to_owned());
            }
            let from = usize::from(visited[0] == "e");
            assert_eq!(visited[from..from + 5], order, "{operation:?}: {visited:?}");
        }
        let outcomes = &local.search.status.outcomes;
        let listed: Vec<_> = outcomes.iter().map(|outcome| outcome.tab).collect();
        let shown = ["e", "b", "d", "a", "c"].map(|label| tab(&local, label));
        assert_eq!(listed, shown);
    }

    /// C9: opening a saved version, returning to its source, and the jump to
    /// a tab with a save conflict.
    #[test]
    fn conflict_routes_expand_the_group() {
        let root = tempfile::tempdir().unwrap();
        let mut local = files(&root, "ab");
        let docs = new_group(&mut local, "a", "Docs");
        let events = inbox(&mut local);
        switch(&mut local, "a");
        local.action(Action::Insert("local ".into())).unwrap();
        fs::write(root.path().join("a"), "disk").unwrap();
        local.action(Action::Save(None)).unwrap();
        saved(&mut local);
        let conflict = wait(&mut local, &events, |event| match event {
            Event::Saved(_, crate::editor::SaveResult::Conflict(conflict), _) => Some(conflict),
            _ => None,
        });

        // The comparison is a tab of its own, outside every group.
        collapse(&mut local, docs, true);
        assert_eq!(active(&local), "b");
        local.action(Action::OpenSavedVersion(conflict)).unwrap();
        settle(&mut local, |local| !local.tab.screen.loading);
        assert_eq!(contents(&mut local), "disk");
        assert_eq!(collapsed(&local), [true], "only its source is in there");
        let source = tab(&local, "a");
        for back in [Action::Switch(source), Action::FocusConflictTab(source)] {
            collapse(&mut local, docs, true);
            assert_ne!(active(&local), "a");
            local.action(back).unwrap();
            assert_eq!(active(&local), "a");
            assert_eq!(collapsed(&local), [false]);
        }
    }

    /// C9: Save Individually shows a scratch of a collapsed group, which stays
    /// active with its group expanded.
    #[test]
    fn save_individually_expands_the_group() {
        let root = tempfile::tempdir().unwrap();
        // The default session cannot be closed.
        let mut local = window(&options(&root));
        local.action(Action::NewSession("Work".into())).unwrap();
        open(&mut local, &root, "a");
        let events = inbox(&mut local);
        local.action(Action::New).unwrap();
        local.action(Action::Insert("kept".into())).unwrap();
        let scratch = local.tab.screen.tab;
        let label = active(&local).to_owned();
        local.summarize();
        let placement = Placement::Ungrouped;
        let session = local.session_scope().unwrap();
        local
            .action(Action::Placement(PlacementRequest::Place {
                session,
                tabs: vec![(scratch.unwrap(), placement)],
                to: PlaceTo::NewGroup {
                    name: "Docs".into(),
                    color: 0,
                },
                gate: None,
            }))
            .unwrap();
        let docs = group(&mut local, "Docs").id;
        collapse(&mut local, docs, true);
        assert_eq!(active(&local), "a");

        local.close_command(CloseCommand::Survey(session));
        let plan = wait(&mut local, &events, |event| match event {
            Event::CloseSurvey(summary) => Some(summary.plan),
            _ => None,
        });
        let choice = CloseChoice::SaveIndividually;
        local
            .action(Action::CloseSession(CloseCommand::Choose(plan, choice)))
            .unwrap();
        wait(&mut local, &events, |event| {
            matches!(event, Event::CloseSaveAs(_, tab, _) if Some(tab) == scratch).then_some(())
        });
        poll(&mut local);
        assert_eq!(active(&local), label);
        assert_eq!(collapsed(&local), [false]);
        local.action(Action::CancelGuard).unwrap();
        assert_eq!(active(&local), label);
        assert_eq!(collapsed(&local), [false]);
    }

    /// C9: the prompt about an unsaved tab that is not shown names it, and
    /// neither switches to it nor expands its group.
    #[test]
    fn a_close_prompt_expands_nothing() {
        let root = tempfile::tempdir().unwrap();
        let mut local = files(&root, "abc");
        let docs = new_group(&mut local, "ab", "Docs");
        switch(&mut local, "b");
        local.action(Action::Insert("new ".into())).unwrap();
        collapse(&mut local, docs, true);
        let events = inbox(&mut local);
        let hidden = tab(&local, "b");
        let section = Placement::Group(docs);
        for guard in [
            Action::Guard(After::Close(hidden)),
            Action::GuardInSection(hidden, section, None),
        ] {
            local.action(guard).unwrap();
            wait(&mut local, &events, |event| {
                matches!(event, Event::Guard(_, After::Close(tab), true) if tab == hidden)
                    .then_some(())
            });
            assert_eq!(active(&local), "c");
            assert_eq!(collapsed(&local), [true]);
            local.action(Action::CancelGuard).unwrap();
        }
    }

    /// C9: attaching shows the session's focus tab, although its group was
    /// saved as collapsed; without a focus tab it shows the first visible one.
    #[test]
    fn attaching_shows_the_focus_tab_or_the_first_visible_one() {
        let root = tempfile::tempdir().unwrap();
        let mut local = files(&root, "abcd");
        let docs = new_group(&mut local, "ab", "Docs");
        switch(&mut local, "b");
        // Another window saves the group as collapsed; this one, which has b
        // active, saves the focus last.
        let mut peer = window(&options(&root));
        collapse(&mut peer, docs, true);
        assert_eq!(active(&peer), "c");
        quit(peer);
        quit(local);
        let mut local = window(&options(&root));
        assert_eq!(active(&local), "b");
        assert_eq!(collapsed(&local), [false]);

        // A window that showed no tab leaves no focus.
        new_group(&mut local, "cd", "More");
        let mut peer = window(&options(&root));
        let more = group(&mut local, "More").id;
        collapse(&mut local, docs, true);
        collapse(&mut local, more, true);
        assert_eq!(active(&local), "-");
        quit(local);
        place(&mut peer, "d", PlaceTo::Ungrouped);
        let mut local = window(&options(&root));
        assert_eq!(shown(&mut local), "Docs:a Docs:b More:c d");
        assert_eq!(active(&local), "d");
        assert_eq!(collapsed(&local), [true, true]);
    }

    /// C9: a change that puts the active tab into a collapsed group, here or
    /// in another window, expands the group.
    #[test]
    fn grouping_the_active_tab_expands_the_group() {
        let root = tempfile::tempdir().unwrap();
        let mut local = files(&root, "abc");
        let docs = new_group(&mut local, "a", "Docs");
        collapse(&mut local, docs, true);
        place(&mut local, "c", PlaceTo::Group(docs));
        assert_eq!(active(&local), "c");
        assert_eq!(collapsed(&local), [false]);

        let mut peer = window(&options(&root));
        switch(&mut local, "b");
        collapse(&mut local, docs, true);
        place(&mut peer, "b", PlaceTo::Group(docs));
        settle(&mut local, |local| collapsed(local) == [false]);
        assert_eq!(active(&local), "b");
        // A tab that is not active joins without expanding it.
        collapse(&mut local, docs, true);
        assert_eq!(active(&local), "-");
        place(&mut peer, "c", PlaceTo::Ungrouped);
        settle(&mut local, |local| active(local) == "c");
        place(&mut peer, "ab", PlaceTo::Ungrouped);
        settle(&mut local, |local| collapsed(local).is_empty());
        assert_eq!(active(&local), "c");
    }

    /// C9, C10: Previous and Next tab walk the visible tabs and wrap.
    #[test]
    fn previous_and_next_skip_collapsed_groups() {
        let root = tempfile::tempdir().unwrap();
        let mut local = files(&root, "abcdef");
        pin(&mut local, "f");
        let one = new_group(&mut local, "ab", "One");
        let two = new_group(&mut local, "c", "Two");
        collapse(&mut local, one, true);
        switch(&mut local, "f");
        let walk = |local: &mut Coordinator, backwards| {
            let tabs = (0..5).map(|_| {
                local.action(Action::CycleTab(backwards)).unwrap();
                active(local).to_owned()
            });
            tabs.collect::<String>()
        };
        assert_eq!(walk(&mut local, false), "cdefc");
        assert_eq!(walk(&mut local, true), "fedcf");
        assert_eq!(collapsed(&local), [true, false]);
        collapse(&mut local, two, true);
        for label in ["d", "e", "f"] {
            close(&mut local, label);
        }
        assert_eq!(walk(&mut local, false), "-----");
        assert_eq!(walk(&mut local, true), "-----");
        assert_eq!(collapsed(&local), [true, true]);
    }

    /// Move the tab from the viewed session to a new one, through the window
    /// `local`, which ungroups it first.
    fn move_away(local: &mut Coordinator, label: &str) {
        let home = local.session_scope().unwrap();
        place(local, label, PlaceTo::Ungrouped);
        switch(local, label);
        local.action(Action::NewSession("Other".into())).unwrap();
        local.action(Action::SelectSession(home)).unwrap();
        assert_eq!(active(local), label);
        settle(local, |local| {
            local.tab.info.is_some() && !local.tab.screen.loading
        });
        let profile = &local.shared.as_ref().unwrap().profile;
        let sessions = profile.call(|registry| registry.page(None)).unwrap();
        let of = |home_session: bool| {
            let mut sessions = sessions.iter();
            let session = sessions.find(|session| (session.id == home) == home_session);
            session
                .map(|session| (session.id, session.membership))
                .unwrap()
        };
        let request = MoveRequest {
            source: of(true),
            destination: of(false),
            tabs: vec![tab(local, label)],
            group: None,
            gate: Arc::default(),
        };
        local.action(Action::MoveTabs(request)).unwrap();
    }

    /// C9: when the active tab is closed or moved away, here or elsewhere, or
    /// cannot be opened, a visible tab is shown and no group expands.
    #[test]
    fn fallbacks_show_visible_tabs_only() {
        let start = || {
            let root = tempfile::tempdir().unwrap();
            let mut local = files(&root, "abcde");
            let one = new_group(&mut local, "ab", "One");
            let two = new_group(&mut local, "c", "Two");
            assert_eq!(shown(&mut local), "One:a One:b Two:c d e");
            collapse(&mut local, two, true);
            (root, local, one)
        };
        // The neighbours on both sides of the active tab.
        let closed: fn(&mut Coordinator, &tempfile::TempDir) = |local, _| close(local, "b");
        let elsewhere: fn(&mut Coordinator, &tempfile::TempDir) = |local, root| {
            let mut peer = window(&options(root));
            close(&mut peer, "b");
            settle(local, |local| count(local) == 4);
        };
        let several: fn(&mut Coordinator, &tempfile::TempDir) = |local, _| {
            for label in ["b", "d", "e"] {
                close(local, label);
            }
        };
        let moved: fn(&mut Coordinator, &tempfile::TempDir) = |local, _| move_away(local, "b");
        let moved_elsewhere: fn(&mut Coordinator, &tempfile::TempDir) = |local, root| {
            place(local, "b", PlaceTo::Ungrouped);
            let mut peer = window(&options(root));
            move_away(&mut peer, "b");
            settle(local, |local| count(local) == 4);
        };
        for (route, change, expected) in [
            ("closed", closed, "d"),
            ("closed elsewhere", elsewhere, "a"),
            ("several closed", several, "a"),
            ("moved", moved, "d"),
            ("moved elsewhere", moved_elsewhere, "d"),
        ] {
            let (root, mut local, _) = start();
            switch(&mut local, "b");
            change(&mut local, &root);
            assert_eq!(active(&local), expected, "{route}");
            assert_eq!(collapsed(&local), [false, true], "{route}");
        }

        // With nothing visible left, no tab is shown.
        for (route, change) in [
            ("closed", closed),
            ("closed elsewhere", elsewhere),
            ("moved", moved),
            ("moved elsewhere", moved_elsewhere),
        ] {
            let (root, mut local, one) = start();
            place(&mut local, "b", PlaceTo::Ungrouped);
            collapse(&mut local, one, true);
            let two = group(&mut local, "Two").id;
            place(&mut local, "de", PlaceTo::Group(two));
            // Grouping the active tab expanded the group.
            switch(&mut local, "b");
            collapse(&mut local, two, true);
            assert_eq!(active(&local), "b", "{route}");
            change(&mut local, &root);
            assert_eq!(active(&local), "-", "{route}");
            assert_eq!(collapsed(&local), [true, true], "{route}");
        }

        // A startup file that cannot be opened.
        let (root, mut local, one) = start();
        collapse(&mut local, one, true);
        switch(&mut local, "e");
        let failed = tab(&local, "e");
        local.start(root.path().into(), vec!["e".into()]);
        local.tab.screen.document = None;
        local.shared_open_failed(failed, &Error::Binary);
        assert_eq!(active(&local), "d");
        assert_eq!(collapsed(&local), [true, true]);
    }

    /// C9: another window closes the active tab and moves its neighbour into a
    /// group that is collapsed here, or out of one. The fallback sees where the
    /// tabs are now, not where they were.
    #[test]
    fn a_fallback_follows_the_changes_that_came_with_it() {
        for joins in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let mut local = files(&root, "abcd");
            let docs = new_group(&mut local, if joins { "a" } else { "ab" }, "Docs");
            let mut peer = window(&options(&root));
            collapse(&mut local, docs, true);
            switch(&mut local, "c");
            if joins {
                place(&mut peer, "d", PlaceTo::Group(docs));
            } else {
                // b comes first among the ungrouped tabs, d is closed too.
                place(&mut peer, "b", PlaceTo::Ungrouped);
                close(&mut peer, "d");
            }
            close(&mut peer, "c");
            settle(&mut local, |local| active(local) != "c");
            assert_eq!(active(&local), "b");
            assert_eq!(collapsed(&local), [true]);
        }
    }

    /// A session whose three tabs are all in the collapsed group Build.
    fn all_collapsed(root: &tempfile::TempDir) -> (Coordinator, Id) {
        let mut local = files(root, "abc");
        let build = new_group(&mut local, "abc", "Build");
        collapse(&mut local, build, true);
        assert_eq!(active(&local), "-");
        (local, build)
    }

    /// C10, C11: with every tab in a collapsed group the window says so, polls
    /// change nothing, and quitting and relaunching returns to the same screen.
    #[test]
    fn no_tab_is_shown_while_every_group_is_collapsed() {
        let root = tempfile::tempdir().unwrap();
        let (mut local, _) = all_collapsed(&root);
        let check = |local: &mut Coordinator, message: &str| {
            poll(local);
            assert_eq!(active(local), "-");
            assert!(!local.tab.screen.loading);
            assert!(local.tab.screen.document.is_none());
            assert_eq!(local.tab.screen.message, message);
            assert_eq!(local.tab.screen.routine, message);
            assert!(collapsed(local).iter().all(|collapsed| *collapsed));
        };
        check(&mut local, "Build collapsed · 3 tabs");
        local.action(Action::CycleTab(false)).unwrap();
        check(&mut local, "Build collapsed · 3 tabs");
        quit(local);

        let mut local = window(&options(&root));
        check(&mut local, "Build collapsed · 3 tabs");
        // The count follows the other windows.
        let mut peer = window(&options(&root));
        close(&mut peer, "a");
        settle(&mut local, |local| count(local) == 2);
        check(&mut local, "Build collapsed · 2 tabs");
        let build = group(&mut local, "Build").id;
        place(&mut peer, "b", PlaceTo::Group(build));
        close(&mut peer, "b");
        settle(&mut local, |local| count(local) == 1);
        check(&mut local, "Build collapsed · 1 tab");
        close(&mut local, "c");
        poll(&mut local);
        assert_eq!(active(&local), "-");
        assert_eq!(local.tab.screen.message, "No open tabs");
    }

    /// C10: whatever makes a tab visible shows it at once.
    #[test]
    fn the_first_tab_to_become_visible_is_shown() {
        let path = |root: &tempfile::TempDir, name: &str| root.path().join(name);
        type Change = fn(&mut Coordinator, Id, &Path);
        let ungroup: Change = |local, build, _| {
            let session = local.session_scope().unwrap();
            let section = Section::Group(build);
            let request = PlacementRequest::Dissolve {
                session,
                section,
                gate: None,
            };
            local.action(Action::Placement(request)).unwrap();
        };
        let remove: Change = |local, _, _| place(local, "b", PlaceTo::Ungrouped);
        let regroup: Change = |local, _, _| {
            new_group(local, "b", "New");
        };
        let pinned: Change = |local, _, _| {
            place(local, "b", PlaceTo::Ungrouped);
            pin(local, "b");
        };
        let add: Change = |local, _, path| {
            local.open_and_switch(path).unwrap();
            settle(local, |local| !local.tab.screen.loading);
        };
        for (name, change, expected) in [
            ("Ungroup All", ungroup, "a"),
            ("Remove from Group", remove, "b"),
            ("a new group", regroup, "b"),
            ("a pin", pinned, "b"),
            ("a new tab", add, "d"),
        ] {
            for elsewhere in [false, true] {
                let root = tempfile::tempdir().unwrap();
                fs::write(path(&root, "d"), "d\n").unwrap();
                let (mut local, build) = all_collapsed(&root);
                if elsewhere {
                    let mut peer = window(&options(&root));
                    change(&mut peer, build, &path(&root, "d"));
                    settle(&mut local, |local| local.tab.screen.tab.is_some());
                } else {
                    change(&mut local, build, &path(&root, "d"));
                }
                assert_eq!(active(&local), expected, "{name}, elsewhere: {elsewhere}");
                let hidden = shown(&mut local).matches("Build:").count();
                let flags = collapsed(&local);
                assert_eq!(flags.contains(&true), hidden > 0, "{name}");
            }
        }
    }

    /// The report of the change that brings a tab back stays readable.
    #[test]
    fn a_report_outlasts_the_tab_that_comes_with_it() {
        let root = tempfile::tempdir().unwrap();
        let (mut local, _) = all_collapsed(&root);
        let report = told(&mut local, |local| {
            place(local, "b", PlaceTo::Ungrouped);
        });
        assert_eq!(active(&local), "b");
        assert_eq!(report, "Removed b from Build");
    }

    /// C11: Open File and New Scratch work while no tab is shown.
    #[test]
    fn a_file_or_scratch_can_be_opened_with_no_tab_shown() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("d"), "d\n").unwrap();
        for (action, expected) in [
            (Action::New, "Untitled 2"),
            (Action::Open(root.path().join("d")), "d"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let (mut local, _) = all_collapsed(&root);
            local.action(action).unwrap();
            settle(&mut local, |local| !local.tab.screen.loading);
            assert_eq!(active(&local), expected);
            assert_eq!(collapsed(&local), [true]);
            local.action(Action::Insert("typed ".into())).unwrap();
            assert!(contents(&mut local).starts_with("typed "));
        }
    }

    /// C12: two windows on one session collapse different groups, and each
    /// falls back among the tabs that it shows itself.
    #[test]
    fn each_window_shows_its_own_tabs() {
        let root = tempfile::tempdir().unwrap();
        let mut local = files(&root, "abc");
        let one = new_group(&mut local, "a", "One");
        let two = new_group(&mut local, "b", "Two");
        let mut peer = window(&options(&root));
        collapse(&mut local, one, true);
        collapse(&mut peer, two, true);
        poll(&mut local);
        poll(&mut peer);
        assert_eq!(collapsed(&local), [true, false]);
        assert_eq!(collapsed(&peer), [false, true]);
        close(&mut local, "c");
        settle(&mut peer, |peer| count(peer) == 2);
        assert_eq!((active(&local), active(&peer)), ("b", "a"));
    }
}
