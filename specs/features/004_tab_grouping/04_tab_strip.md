# 04 — Tab strip

Stage version `0.4.0-dev.4`. Base `feat/tab-grouping` with stages 01–03
merged. Implementation branch `stage/tab_strip` when authorized.

## Outcome

The tab strip shows pinned tabs in a fixed area at the left and each group as
a colored chip followed by its tabs. Clicking a chip collapses or expands the
group in this window. Previous and Next tab, the tab shown after a close and
every route that activates a tab respect collapsed groups. A window whose
tabs are all folded away shows the empty-session screen.

## Layout

The strip is the first row left of the header buttons, `W` cells wide, as
today. From the left: the pinned area, then the scrolling area.

```text
│▪main.rs│▪lib.rs║   │ Docs ▸ │README.md ×│notes.txt ×│ Build ▸ │Cargo.toml ×│      6›│ [Session 1] [Tabs] [Menu] [Quit]
──────────────────────━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━──────────────────────────────────────────
```

### Pinned area

- Present only when the session has pinned tabs.
- A pinned heading is `▪` in blue 32 followed by the tab's label (markers,
  then name) in at most 12 cells, cut with `…` at the end so markers
  survive. It has no trailing space and no `×`. Headings are separated by
  `│`; the area ends with `║` in place of the last divider.
- The area is at most `W / 2` cells, rounded down, and never scrolls:
  1. Labels at up to 12 cells, if that fits.
  2. Otherwise labels shrink evenly, the longest first, to no less than 4
     cells.
  3. Otherwise the first `k` pinned tabs are shown at 4 cells, `k` as large
     as fits, followed by a slot `▪+N` for the `N` that are not shown. When
     the active tab is pinned and would not be shown, it takes the last shown
     heading's place.
  4. When not even one heading fits beside the slot, the area is the slot
     alone, written `▪N` with `N` the number of pinned tabs.
- The active pinned heading is bold reverse video, including its `▪`.

```text
│▪main…│▪lib.…│▪app.…│▪ui.rs│▪conf…│▪+3║   │ Docs 2 ▾ │todo.md ×│NOTES.md ×│        2›│ [Session 1] [Tabs] [Menu] [Quit]
```

```text
│▪mai…║3›│  [Sess…] [Tabs] [Menu] [Quit]
```

```text
│▪2║‹ D ▸ │ [Sess…] [Tabs] [Menu] [Quit]
```

### Scrolling area

- Holds, in display order, each group's chip followed by its tabs when the
  group is expanded, then the ungrouped tabs. Unpinned headings are drawn as
  today (label, space, `×`, divider; up to 30 cells, shrinking to 16).
- **Chip.** A space, the group name, a space, `▸`, a space when expanded
  (` Docs ▸ `); a space, the name, a space, the tab count, a space, `▾`, a
  space when collapsed (` Build 3 ▾ `); bold black on the group's color,
  then a divider. A collapsed chip shows `!` before the name when any of its
  tabs needs attention and `*` when any is modified (`!` first when both).
- **Fitting.** When the items do not all fit, heading labels shrink to 16
  cells as today; then chip names shrink evenly to no less than 8 cells, cut
  with `…`; then a window of items is shown with counted arrows. In a strip
  too narrow to show one whole item beside the arrows, the item is cut
  further as today, a chip name down to one cell.
- **Scroll units.** An expanded chip and its first heading scroll together
  as one unit. A collapsed chip is a unit. Every other heading is a unit.
  The wheel over any part of the strip and a click on an arrow scroll by one
  unit, as today, without switching tabs.
- **Arrows.** When the area scrolls, the slot for `‹N` follows `║` (or
  starts the strip when nothing is pinned) and `N›` ends the area, as today.
  `N` is the number of tabs hidden on that side: one per hidden heading plus
  the tab count of each hidden collapsed chip.
- Switching tabs brings the active tab's heading into view, and its chip
  with it when it is the group's first tab.

### Group rule

The rule row under the strip is drawn as `━` in the group's color from under
the chip's first cell through the divider after the group's last shown
heading, or after the chip when collapsed. When the chip is scrolled out of
view the rule still marks the group's shown headings. Everywhere else the
rule is unchanged.

### Colors

Indices 0 to 7 map to the 256-color shades 69, 178, 71, 167, 175, 140, 80
and 209. Chip text is bold black. The group is always also identified by its
name and arrow, so color is never the only cue.

## Collapse and expand

Each window has its own collapsed set (stage 02 stores and restores it).

- **Collapse.** Left click on an expanded chip, or `collapse_tab_group`,
  collapses the group. If it holds the active tab, the window switches to the
  next visible tab after the group in display order, or else the nearest
  visible tab before it. If there is none, the active tab is parked as on a
  tab switch and the window shows no tab ([below](#no-tab-shown)).
- **Expand.** Left click on a collapsed chip expands the group and switches
  to its first tab.
- **Invariant.** The active tab is never in a collapsed group. Whenever a
  tab in a collapsed group becomes active (Tabs pane, folder panel, Open of
  an already open file, a search result or a wrap to a match in another tab,
  a saved-version comparison's source, Recovery, attaching to a session
  whose focus tab is in a group saved as collapsed, another window grouping
  this window's active tab) its group expands in this window first.
- **Navigation.** Previous and Next tab walk the visible tabs in display
  order and wrap. With no visible tab they do nothing.
- **After a close.** When the active tab closes, the window shows the next
  visible tab in display order, or else the previous visible one, or else no
  tab. A close never expands a group.
- **Arrivals.** While no tab is shown, a visible tab that appears (opened
  here or added by another window) is shown, as a first arrival is today.
- A deleted group leaves the collapsed set. A group first seen from another
  window starts with its saved flag.

`collapse_tab_group`, label **Collapse Tab Group**, joins **Menu → Tabs**
with no default key. On an ungrouped or pinned active tab it reports `NAME is
not in a group.` Expanding from the keyboard is done by opening one of the
group's tabs from the Tabs pane.

### No tab shown

```text
│ Build 3 ▾ │                                                                           [Session 1] [Tabs] [Menu] [Quit]
─━━━━━━━━━━━━───────────────────────────────────────────────────────────────────────────────────────────────────────────
   Open File (Ctrl+O)
   New Scratch (Ctrl+N)
```

The content area is the empty-session screen with **Open File** and **New
Scratch**; the strip shows the chips instead of `No open tabs`; the status
row shows no error. Commands that need a tab behave as in an empty session.
The Tabs button and pane work, and opening any tab from the pane expands its
group and shows it.

## Mouse

| Target | Left click |
| --- | --- |
| Pinned heading | Switch to the tab |
| `▪+N` or `▪N` slot | Open the Tabs pane |
| Chip | Collapse or expand |
| Heading label, `×`, arrows | As today |

A press on one target released on another does nothing, as today. Right
click is stage 07.

## Acceptance and checks

| Check | Criterion |
| --- | --- |
| C1 | Layout fixtures at 120, 100, 80, 60, 40 columns and the minimum strip width, for: no pins or groups (identical to stage 03 output), two pinned and two groups, eight pinned, twelve groups, 150 tabs. Each matches the rules above cell for cell; the four mockup rows in this file are among them. |
| C2 | The pinned area never exceeds half the strip, never scrolls, always shows the active pinned tab, and its slot counts the pinned tabs not shown. |
| C3 | Pinned labels keep markers when cut; wide characters are never split. |
| C4 | Chips: expanded and collapsed forms, count, `!` and `*` on a collapsed chip, name shrinking, color per index. |
| C5 | Scroll units and arrow counts: an expanded chip never scrolls apart from its first heading; counts equal hidden tabs including those behind hidden collapsed chips; wheel and arrow clicks move one unit; switching brings the active heading into view. |
| C6 | The group rule spans exactly the specified cells, for expanded, collapsed and partly scrolled groups, and adjacent groups meet without a gap. |
| C7 | Collapsing a group without the active tab hides its headings only. Collapsing the active tab's group switches to the next visible tab, else the previous, else shows no tab; the parked tab keeps its caret, selection, undo history and unsaved edits. |
| C8 | Expanding from the chip shows the group's first tab. |
| C9 | Each route in the invariant list expands the group before showing the tab; one test per route. |
| C10 | F7 and F8 skip collapsed groups and wrap; closing the active tab picks the next visible tab and never expands a group; with all tabs collapsed, closing nothing is possible and F7, F8 and Ctrl+W do nothing. |
| C11 | No tab shown: screen, strip and status row as specified; Open File and New Scratch work and the new tab is shown; a tab added by another window is shown. |
| C12 | Collapsed state is per window: two windows on one session collapse different groups; each keeps its own; a third window starts from the last saved flags; relaunch restores them. |
| C13 | Hit testing: every target in the mouse table, at each fixture width; a click on the divider or rule does nothing. |
| C14 | `collapse_tab_group` from the Actions menu and a user binding. |
| C15 | PTY: pin a tab, create a group, click its chip to collapse and expand, scroll the strip with the wheel while the pinned heading stays, relaunch and find the collapsed group still collapsed. |
| Regression | `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`; the 150-tab budget test of stage 01 still passes with ten groups. |

Live checks pending for stage 08: the eight colors under bold black text on
dark and light themes in macOS Terminal, iTerm2 and Ubuntu Ptyxis; `▪`, `║`,
`▸`, `▾` and `━` glyph widths in those terminals' default fonts; chip clicks
with mouse reporting on.

## Implementation notes and amendments

None yet.

## Validation record

Pending. The stage is a design draft.
