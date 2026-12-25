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
