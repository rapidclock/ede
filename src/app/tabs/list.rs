//! What the Tabs pane lists: the session's tabs below the headings of their
//! sections or, with a filter, the tabs that match it.

use super::{Button, Row, Target};
use crate::{
    editor::{Screen, TabId},
    recovery::catalog::Placement,
    text::safe,
};
use grep_matcher::Matcher;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
};

/// The shortest list that has blank rows between its sections.
const MIN_SPACED_ROWS: u16 = 6;

/// Where a row is in the list, and what it stands for.
#[derive(Clone, Debug)]
pub(crate) struct Place {
    /// Its line in a list without blank lines, and in one with them.
    line: [usize; 2],
    /// Its tab or, for a heading, all the tabs of its section, by their place
    /// among the session's tabs. A filter can hide some of them.
    pub(crate) tabs: Range<usize>,
    /// The place of its group among the session's groups.
    pub(crate) group: Option<usize>,
    /// No other row of its section is shown below it.
    pub(crate) last: bool,
    /// How many of `tabs` are checked.
    pub(crate) checked: usize,
}

/// The list for one state of the session, the filter and the checks.
///
/// All that takes a look at every tab is worked out here, once. Drawing the
/// pane then costs what its visible rows cost.
#[derive(Debug, Default)]
pub(crate) struct List {
    /// The rows without blank lines, and with one below each section.
    lines: [Arc<[Option<Row>]>; 2],
    places: HashMap<Row, Place>,
    /// How many tabs are shown.
    pub(crate) matching: usize,
    /// How many lines there are without a filter, blank ones included.
    pub(crate) unfiltered: usize,
    /// How many checked tabs are not shown.
    pub(crate) hidden: usize,
    /// The actions that apply to the checked tabs.
    pub(super) actions: Vec<Button>,
}

impl List {
    pub(super) fn new(screen: &Screen, filter: &str, checked: Option<&HashSet<TabId>>) -> Self {
        let filter = Filter::new(filter);
        let groups = screen.groups.iter().enumerate();
        let groups: HashMap<_, _> = groups.map(|(at, group)| (group.id, at)).collect();
        let is_checked = |at: usize| checked.is_some_and(|ids| ids.contains(&screen.tabs[at].id));
        let mut list = Self::default();
        let mut lines = [Vec::new(), Vec::new()];
        // Whether the section above has a heading: in the session, and among
        // the sections shown.
        let (mut headed, mut headed_shown) = (false, false);
        let mut start = 0;
        for section in screen.tabs.chunk_by(|a, b| a.placement == b.placement) {
            let tabs = start..start + section.len();
            start = tabs.end;
            let heading = Row::heading(section[0].placement);
            list.unfiltered += section.len() + usize::from(heading.is_some()) + usize::from(headed);
            headed = heading.is_some();

            let group = match section[0].placement {
                Placement::Group(id) => groups.get(&id).copied(),
                Placement::Ungrouped | Placement::Pinned => None,
            };
            let whole = group.is_some_and(|at| filter.matches(&safe(&screen.groups[at].name)));
            let matches = |at: &usize| whole || filter.matches(&screen.tabs[*at].label);
            let shown: Vec<_> = tabs.clone().filter(matches).collect();
            let checked = tabs.clone().filter(|at| is_checked(*at)).count();
            let checked_shown = shown.iter().filter(|at| is_checked(**at)).count();
            list.hidden += checked - checked_shown;
            list.matching += shown.len();
            let Some(&last) = shown.last() else {
                continue;
            };
            if headed_shown {
                lines[1].push(None);
            }
            headed_shown = heading.is_some();
            let heading = heading.map(|row| (row, tabs, false, checked));
            let shown = shown.iter().map(|&at| {
                let row = Row::Tab(screen.tabs[at].id);
                (row, at..at + 1, at == last, usize::from(is_checked(at)))
            });
            for (row, tabs, last, checked) in heading.into_iter().chain(shown) {
                let place = Place {
                    line: [lines[0].len(), lines[1].len()],
                    tabs,
                    group,
                    last,
                    checked,
                };
                list.places.insert(row, place);
                lines.iter_mut().for_each(|lines| lines.push(Some(row)));
            }
        }
        list.lines = lines.map(Into::into);
        if let Some(checked) = checked.filter(|_| !list.is_empty()) {
            list.actions = Target::Checked(checked).actions(screen);
        }
        list
    }

    /// The lines of a list that shows `rows` of them: its rows in display
    /// order, with `None` for the blank line after a section. A short list has
    /// no blank lines.
    pub(crate) fn lines(&self, rows: u16) -> &Arc<[Option<Row>]> {
        &self.lines[usize::from(rows >= MIN_SPACED_ROWS)]
    }

    /// The filter matches no tab, or there are none.
    pub(crate) fn is_empty(&self) -> bool {
        self.places.is_empty()
    }

    /// The rows, without the blank lines.
    pub(super) fn rows(&self) -> impl Iterator<Item = Row> {
        self.lines[0].iter().copied().flatten()
    }

    /// The row the highlight goes to when the filter hides its own: the first
    /// tab's, or else the first one.
    pub(super) fn first(&self) -> Option<Row> {
        let tab = self.rows().find(|row| matches!(row, Row::Tab(_)));
        tab.or_else(|| self.rows().next())
    }

    pub(crate) fn place(&self, row: Row) -> Option<&Place> {
        self.places.get(&row)
    }

    /// The line that `row` is on in a list that shows `rows` lines.
    pub(super) fn line(&self, row: Row, rows: u16) -> Option<usize> {
        let place = self.place(row)?;
        Some(place.line[usize::from(rows >= MIN_SPACED_ROWS)])
    }
}

/// Finds the filter's text in names, whatever its case. Every name has an empty
/// one.
struct Filter(Option<RegexMatcher>);

impl Filter {
    fn new(text: &str) -> Self {
        let matcher = (!text.is_empty()).then(|| {
            RegexMatcherBuilder::new()
                .fixed_strings(true)
                .case_insensitive(true)
                .build(text)
                .expect("the field holds little text")
        });
        Self(matcher)
    }

    fn matches(&self, name: &str) -> bool {
        self.0
            .as_ref()
            .is_none_or(|text| text.is_match(name.as_bytes()).unwrap_or(false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::{
            AppState, Intent, Modal,
            groups::tests::*,
            tabs::tests::{check, checked, current, highlight, open_at, pane, press, row},
        },
        command::Command,
        editor::{Action, Event},
        input::Input,
        ui::Control,
    };
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::layout::Rect;

    const TABS: &str = "*Main.rs *lib.rs Build:alpha.txt Build:build.rs Docs:rebuild.md Docs:notes \
                        a.b axb BUILD-plan.md";

    fn filter(app: &AppState) -> &str {
        &pane(app).filter().text
    }

    /// Empty the filter and type `text` into it.
    fn type_filter(app: &mut AppState, text: &str) {
        app.focus = Some(Control::TabsFilter);
        if !filter(app).is_empty() {
            assert!(key(app, KeyCode::Esc).is_none());
        }
        for ch in text.chars() {
            assert!(key(app, KeyCode::Char(ch)).is_none());
        }
        assert_eq!(filter(app), text);
    }

    fn name(app: &AppState, row: Row) -> String {
        match row {
            Row::Pinned => "[Pinned]".into(),
            Row::Group(id) => {
                let group = app.screen.groups.iter().find(|group| group.id == id);
                format!("[{}]", group.unwrap().name)
            }
            Row::Tab(id) => {
                let tab = app.screen.tabs.iter().find(|tab| tab.id == id);
                tab.unwrap().label.to_string()
            }
        }
    }

    /// The rows of the list.
    fn listed(app: &AppState) -> String {
        let list = pane(app).list(&app.screen);
        let rows: Vec<_> = list.rows().map(|row| name(app, row)).collect();
        rows.join(" ")
    }

    fn current_name(app: &AppState) -> String {
        current(app).map_or("nothing".into(), |row| name(app, row))
    }

    fn checks(app: &AppState) -> String {
        let checked = checked(app);
        let tabs = app.screen.tabs.iter();
        let tabs = tabs.filter(|tab| checked.contains(&tab.id));
        let names: Vec<_> = tabs.map(|tab| tab.label.to_string()).collect();
        names.join(" ")
    }

    /// Stage 04, C10: a tab is listed when the text is in its name, whatever
    /// its case, or in its group's name. Nothing in the text is a wildcard.
    #[test]
    fn the_filter_finds_names_and_groups() {
        let mut app = session(TABS, "lib.rs");
        app.open_tabs();
        let all = "[Pinned] Main.rs lib.rs [Build] alpha.txt build.rs [Docs] rebuild.md notes a.b \
                   axb BUILD-plan.md";
        assert_eq!(listed(&app), all);
        for (text, expected) in [
            // The group's name matches, so all of its tabs are listed.
            (
                "BUILD",
                "[Build] alpha.txt build.rs [Docs] rebuild.md BUILD-plan.md",
            ),
            ("rebuild", "[Docs] rebuild.md"),
            ("alpha", "[Build] alpha.txt"),
            ("MAIN.", "[Pinned] Main.rs"),
            ("a.b", "a.b"),
            (".*", ""),
            ("pinned", ""),
            // Blanks count.
            (" a", ""),
            ("notes ", ""),
        ] {
            type_filter(&mut app, text);
            assert_eq!(listed(&app), expected, "{text:?}");
        }
        assert!(key(&mut app, KeyCode::Esc).is_none());
        assert_eq!(listed(&app), all);

        // Case is folded as Unicode's simple rules do.
        let mut app = session("été.txt Straße.txt σας \u{212a}elvin", "σας");
        app.open_tabs();
        for (text, expected) in [
            ("ÉTÉ", "été.txt"),
            ("STRAẞE", "Straße.txt"),
            ("STRASSE", ""),
            ("ΣΑΣ", "σας"),
            ("k", "\u{212a}elvin"),
        ] {
            type_filter(&mut app, text);
            assert_eq!(listed(&app), expected, "{text:?}");
        }
    }

    /// Stage 04, C10: the highlight stays on its row as long as the filter
    /// shows it, and otherwise goes to the first tab.
    #[test]
    fn the_highlight_stays_on_a_row_that_is_shown() {
        let mut app = session(TABS, "lib.rs");
        for (at, text, expected) in [
            ("build.rs", "build", "build.rs"),
            ("Docs", "rebuild", "[Docs]"),
            ("notes", "build", "alpha.txt"),
            ("Pinned", "notes", "notes"),
            ("lib.rs", "nothing", "nothing"),
        ] {
            open_at(&mut app, at);
            type_filter(&mut app, text);
            assert_eq!(current_name(&app), expected, "{at} {text}");
        }
        // The rows are back with the first one that fits the shorter text.
        key(&mut app, KeyCode::Home);
        for _ in 0..3 {
            key(&mut app, KeyCode::Delete);
        }
        assert_eq!(filter(&app), "hing");
        assert_eq!(current_name(&app), "nothing");
        assert!(key(&mut app, KeyCode::Esc).is_none());
        assert_eq!(current_name(&app), "Main.rs");

        // A tab that goes leaves the highlight to the nearest one shown.
        open_at(&mut app, "build.rs");
        type_filter(&mut app, "build");
        update(
            &mut app,
            "*Main.rs *lib.rs Build:alpha.txt Docs:rebuild.md Docs:notes a.b axb BUILD-plan.md",
        );
        assert_eq!(
            listed(&app),
            "[Build] alpha.txt [Docs] rebuild.md BUILD-plan.md"
        );
        assert_eq!(current_name(&app), "[Docs]");
        // One that comes is listed when it matches.
        update(&mut app, "Build:alpha.txt x builder y");
        assert_eq!(listed(&app), "[Build] alpha.txt builder");
    }

    /// Stage 04, C10: what is typed or pasted while the list has the focus goes
    /// to the filter, except a Space, which checks the row as before.
    #[test]
    fn typing_in_the_list_starts_the_filter() {
        let mut app = session(TABS, "lib.rs");
        app.open_tabs();
        assert_eq!(app.focus, Some(Control::TabList));
        assert!(key(&mut app, KeyCode::Char('b')).is_none());
        assert_eq!(app.focus, Some(Control::TabsFilter));
        assert!(key(&mut app, KeyCode::Char(' ')).is_none());
        assert_eq!(filter(&app), "b ");
        assert!(!pane(&app).multi_select());

        app.open_tabs();
        assert_eq!(filter(&app), "", "it is empty each time the pane opens");
        assert!(key(&mut app, KeyCode::Char(' ')).is_none());
        assert_eq!(filter(&app), "");
        assert_eq!(checks(&app), "lib.rs");
        assert_eq!(app.focus, Some(Control::TabList));
        // A button does not take text.
        app.focus = Some(Control::TabListBack);
        assert!(key(&mut app, KeyCode::Char('b')).is_none());
        assert_eq!(filter(&app), "");

        for from in [Control::TabList, Control::TabsFilter, Control::TabListBack] {
            app.open_tabs();
            app.focus = Some(from);
            let mut spool = crate::spool::Spool::temporary();
            spool.append(b"build").unwrap();
            let area = layout(&mut app, AREA);
            let sent = app.input(Input::Paste(spool.into()), &area);
            let Some(Intent::Editor(Action::FieldPaste(_, generation))) = sent else {
                assert_eq!(from, Control::TabListBack);
                continue;
            };
            // What is typed meanwhile comes after it.
            assert!(key(&mut app, KeyCode::Char('.')).is_none());
            app.event(Event::FieldPaste(generation, Ok("build".into())));
            assert_eq!(filter(&app), "build.");
            assert_eq!(listed(&app), "[Build] build.rs [Docs] rebuild.md");
            assert_eq!(app.focus, Some(Control::TabsFilter));
        }
        // A paste that ends after the pane was opened again is not for it.
        app.open_tabs();
        let mut spool = crate::spool::Spool::temporary();
        spool.append(b"build").unwrap();
        let area = layout(&mut app, AREA);
        let Some(Intent::Editor(Action::FieldPaste(_, generation))) =
            app.input(Input::Paste(spool.into()), &area)
        else {
            panic!("the paste was not taken");
        };
        app.open_tabs();
        app.event(Event::FieldPaste(generation, Ok("build".into())));
        assert_eq!(filter(&app), "");
    }

    /// Stage 04, C10: the keys of a text field edit the filter. Up, Down and
    /// paging move the highlight, and Enter acts on it, with the focus kept.
    #[test]
    fn keys_in_the_filter() {
        let mut app = session(TABS, "lib.rs");
        app.open_tabs();
        type_filter(&mut app, "bujld");
        for code in [KeyCode::Left, KeyCode::Left, KeyCode::Backspace] {
            assert!(key(&mut app, code).is_none());
        }
        assert!(key(&mut app, KeyCode::Char('i')).is_none());
        assert_eq!(filter(&app), "build");
        assert_eq!(current_name(&app), "alpha.txt");
        for (code, expected) in [
            (KeyCode::Down, "build.rs"),
            (KeyCode::Down, "[Docs]"),
            (KeyCode::PageDown, "BUILD-plan.md"),
            (KeyCode::Up, "rebuild.md"),
            (KeyCode::PageUp, "[Build]"),
            (KeyCode::Down, "alpha.txt"),
        ] {
            assert!(key(&mut app, code).is_none());
            assert_eq!(current_name(&app), expected, "{code:?}");
            assert_eq!(app.focus, Some(Control::TabsFilter));
        }
        // Home, End and Delete are for the text.
        assert!(key(&mut app, KeyCode::Home).is_none());
        assert!(key(&mut app, KeyCode::Delete).is_none());
        assert!(key(&mut app, KeyCode::End).is_none());
        assert!(key(&mut app, KeyCode::Char('-')).is_none());
        assert_eq!(filter(&app), "uild-");
        assert_eq!(current_name(&app), "BUILD-plan.md");
        let plan = id(&app, "BUILD-plan.md");
        let entered = key(&mut app, KeyCode::Enter);
        assert!(matches!(
            entered,
            Some(Intent::Editor(Action::Switch(tab))) if tab == plan
        ));

        // With Multi Select on, Enter checks the row.
        app.open_tabs();
        check(&mut app, &[]);
        type_filter(&mut app, "axb");
        assert!(key(&mut app, KeyCode::Enter).is_none());
        assert_eq!(checks(&app), "axb");
        assert_eq!(app.focus, Some(Control::TabsFilter));

        // The key of Find goes to the filter, wherever the focus is.
        app.open_tabs();
        let find = KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL);
        for from in [Control::TabList, Control::TabListBack, Control::TabsFilter] {
            app.focus = Some(from);
            let area = layout(&mut app, AREA);
            assert!(app.input(Input::Key(find), &area).is_none());
            assert_eq!(app.focus, Some(Control::TabsFilter));
            assert_eq!(filter(&app), "");
        }

        // A click puts the caret where it is.
        type_filter(&mut app, "build");
        let area = layout(&mut app, AREA).target_area(Control::TabsFilter);
        let area = area.unwrap();
        app.focus = Some(Control::TabList);
        assert!(click(&mut app, area.x + 2, area.y).is_none());
        assert_eq!(app.focus, Some(Control::TabsFilter));
        assert_eq!(pane(&app).filter().caret, 2);
    }

    /// The filter holds 256 characters. More is refused and changes nothing.
    #[test]
    fn the_filter_has_a_longest_text() {
        let mut app = session("a é", "a");
        app.open_tabs();
        app.focus = Some(Control::TabsFilter);
        let area = layout(&mut app, AREA);
        let long = "é".repeat(256);
        assert!(app.input(Input::Text(long.clone()), &area).is_none());
        assert_eq!(filter(&app), long);
        assert_eq!(listed(&app), "");
        assert!(key(&mut app, KeyCode::Char('x')).is_none());
        assert_eq!(filter(&app), long);
        assert!(app.field_error.is_some());
        assert!(key(&mut app, KeyCode::Backspace).is_none());
        assert_eq!(filter(&app).chars().count(), 255);
    }

    /// Stage 04, C10: Escape empties the filter first and closes the pane when
    /// it is empty. **Back** and a click outside close it at once.
    #[test]
    fn escape_empties_the_filter_first() {
        for from in [
            Control::TabsFilter,
            Control::TabList,
            Control::TabListBack,
            Control::TabsButton(Button::Close),
        ] {
            let mut app = session(TABS, "lib.rs");
            app.open_tabs();
            type_filter(&mut app, "lib");
            app.focus = Some(from);
            assert!(key(&mut app, KeyCode::Esc).is_none());
            assert_eq!(filter(&app), "");
            assert_eq!(app.focus, Some(from));
            assert!(key(&mut app, KeyCode::Esc).is_none());
            assert!(app.modal.is_none(), "{from:?}");
        }
        let close: [fn(&mut AppState); 3] = [
            |app| assert!(click_on(app, Control::TabListBack).is_none()),
            |app| {
                app.focus = Some(Control::TabListBack);
                assert!(key(app, KeyCode::Enter).is_none());
            },
            |app| assert!(click(app, 0, 5).is_none()),
        ];
        for close in close {
            let mut app = session(TABS, "lib.rs");
            app.open_tabs();
            type_filter(&mut app, "lib");
            close(&mut app);
            assert!(app.modal.is_none(), "{:?}", app.modal);
        }
    }

    /// Stage 04, C10: checks last while the filter changes, **Select All**
    /// adds the tabs shown, and the buttons act on every checked tab.
    #[test]
    fn tabs_are_checked_with_several_filters() {
        let mut app = session(TABS, "lib.rs");
        app.open_tabs();
        press(&mut app, Button::MultiSelect);
        type_filter(&mut app, "notes");
        press(&mut app, Button::SelectAll);
        assert_eq!(checks(&app), "notes");
        type_filter(&mut app, "build");
        press(&mut app, Button::SelectAll);
        assert_eq!(
            checks(&app),
            "alpha.txt build.rs rebuild.md notes BUILD-plan.md"
        );
        type_filter(&mut app, "rebuild");
        assert_eq!(pane(&app).list(&app.screen).hidden, 4);
        press(&mut app, Button::Close);
        assert_eq!(app.tab_close.as_ref().unwrap().total, 5);

        // **Clear Selection** clears hidden checks too.
        let mut app = session(TABS, "lib.rs");
        app.open_tabs();
        let every: Vec<_> = app.screen.tabs.iter().map(|tab| tab.id).collect();
        check(&mut app, &every);
        type_filter(&mut app, "notes");
        press(&mut app, Button::ClearSelection);
        assert_eq!(checks(&app), "");

        // A heading stands for its whole section, also when it is checked.
        let build = row(&app, "Build");
        type_filter(&mut app, "alpha");
        highlight(&mut app, build);
        app.focus = Some(Control::TabList);
        assert!(key(&mut app, KeyCode::Char(' ')).is_none());
        assert_eq!(checks(&app), "alpha.txt build.rs");
    }

    /// Stage 04, C10: the buttons of a heading act on its whole section,
    /// whatever the filter shows of it.
    #[test]
    fn a_heading_acts_on_its_whole_section() {
        let mut app = session(TABS, "a.b");
        open_at(&mut app, "Docs");
        type_filter(&mut app, "rebuild");
        assert_eq!(current_name(&app), "[Docs]");
        let docs = group(&app, "Docs");
        let sent = press(&mut app, Button::UngroupAll);
        let Some(Intent::Editor(Action::Placement(request))) = sent else {
            panic!("nothing was ungrouped");
        };
        assert!(format!("{request:?}").contains(&format!("{docs:?}")));
        app.placing = false;
        press(&mut app, Button::CloseGroup);
        assert_eq!(app.tab_close.as_ref().unwrap().total, 2);
    }

    /// Without a match there is nothing to act on, also with tabs checked.
    #[test]
    fn no_match_has_no_actions() {
        let mut app = session(TABS, "a.b");
        app.open_tabs();
        type_filter(&mut app, "nothing");
        assert_eq!(pane(&app).actions(&app.screen), []);
        assert!(key(&mut app, KeyCode::Enter).is_none());
        assert!(matches!(app.modal, Some(Modal::Tabs(_))));
        let tab = id(&app, "a.b");
        check(&mut app, &[tab]);
        assert_eq!(pane(&app).actions(&app.screen), []);
        assert_eq!(checks(&app), "a.b");
    }

    /// Stage 04: the list is worked out once for the tabs, the filter and the
    /// checks, and not again for a drawing or for another caret.
    #[test]
    fn the_list_is_kept_until_something_changes() {
        let mut app = session(TABS, "a.b");
        app.open_tabs();
        type_filter(&mut app, "build");
        let list = |app: &AppState| pane(app).list(&app.screen);
        let first = list(&app);
        draw(&mut app, Rect::new(0, 0, 80, 24));
        let screen = app.screen.clone();
        app.update(screen, false);
        for code in [KeyCode::Left, KeyCode::Down] {
            assert!(key(&mut app, code).is_none());
        }
        assert!(Arc::ptr_eq(&first, &list(&app)));
        assert!(key(&mut app, KeyCode::Backspace).is_none());
        let second = list(&app);
        assert!(!Arc::ptr_eq(&first, &second));
        let area = layout(&mut app, AREA);
        app.input(Input::Command(Command::SelectAll), &area);
        assert!(Arc::ptr_eq(&second, &list(&app)));
        press(&mut app, Button::MultiSelect);
        assert!(!Arc::ptr_eq(&second, &list(&app)));
    }
}
