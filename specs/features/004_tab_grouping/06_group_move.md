# 06 — Group move

Stage version `0.4.0-dev.6`. Base `feat/tab-grouping` with stages 01–05
merged. Implementation branch `stage/group_move` when authorized.

## Outcome

A whole group moves to another session in one step, from its row in the Tabs
pane. The group arrives with its tabs, their order and, where possible, its
name and color. This is the only way a grouped tab changes session. Pinned
tabs still never move, and a single grouped tab still cannot.

## Where it starts

- Tabs pane, Multi Select off, a group row highlighted: `[Move to Session]`
  (short label `Move`) appears between `[Ungroup All]` and `[Close Group]`.
- Nowhere else in this stage. With Multi Select on, checking every tab of a
  group does not offer a group move; the button rules of
  [stage 05](05_tabs_pane.md#multi-select-on) are unchanged.
- Without a session the button is absent.

The button opens today's session list in move mode. Its heading names the
group and its tab count in place of the tab count it shows for tabs. Choosing
a session (Enter, double-click or **Move Here**) and cancelling (Escape,
**Back**, outside click, returning to the pane with the group row still
highlighted) work as they do for tabs.

## The move

One registry transaction, all or nothing:

- The request names the group, every tab of it by `TabAuthority`, and the
  destination with its expected `membership`, as a move of tabs does. If the
  group's tabs in the catalog are not exactly the tabs named, it is refused
  with `Group changed in another window. Try again.` If the group is gone:
  `That group no longer exists.`
- Every check that applies to moving those tabs individually applies
  unchanged, with today's messages: room in the destination (150 tabs),
  duplicate paths, live streams, unresolved work in another window, a
  changed destination. A group that holds a stdin, follower or remote tab
  therefore cannot move while that tab is in it (`Cannot move a live
  stream`); the README says so.
- The tabs move as tabs move today (new `membership`, appended after the
  destination's last tab in their relative order) and stay in the group.
- The group record moves with them. It keeps its ID. In the destination it
  counts as created by this transaction, so it is the last group there, and
  its saved collapsed flag is cleared.
- **Name.** Kept when no group in the destination has it, ignoring case.
  Otherwise the first free candidate of `Name (2)`, `Name (3)`, … is used.
  A candidate that would exceed 24 cells or 96 bytes is built from the
  original name cut at a character boundary and trimmed so that it fits;
  the search continues with the cut name until a candidate is free.
- **Color.** Kept when no group in the destination uses it; otherwise
  `pick_color` over the destination's groups.
- Nothing else in either session changes placement.

## Afterwards

- The source window stays in the source session, as after a move of tabs.
  The group and its tabs leave its strip and pane. If the active tab moved,
  the window shows a visible tab chosen by the fallback for a moved tab
  ([stage 04](04_tab_strip.md#which-tab-is-shown)). Unsaved edits travel
  with their tabs exactly as they do in a move of tabs today.
- Windows attached to the destination see the group appear after their
  other groups, expanded, at their next reconcile.
- As after a move of tabs today, a completed move closes the session list
  and the pane and returns to the editor.
- Status row: `Moved group NAME to SESSION`, or `Moved group NAME to SESSION
  as NEWNAME` when it was renamed.
- A refusal leaves both sessions unchanged and is shown where a refused move
  of tabs is shown today.

## Acceptance and checks

| Check | Criterion |
| --- | --- |
| C1 | The button is present only on a group row with Multi Select off; absent on tab rows of a group, on the Pinned row, with Multi Select on and without a session. |
| C2 | A three-tab group moves: tabs, relative order, name and color arrive; the source no longer has the group; both catalogs pass the audit; relaunch shows the same. |
| C3 | Name collision: `Docs` arrives as `Docs (2)`, then `Docs (3)`; comparison ignores case; a 24-cell name is cut so the suffixed name fits, with wide characters intact; a cut candidate that is itself taken moves on to the next number. |
| C4 | Color collision draws a free color in the destination; with all eight used there, it follows `pick_color`. |
| C5 | Each blocker refuses the whole move and leaves both sessions byte-identical in the catalog: full destination, duplicate path, a live stream in the group, unresolved work in another window, destination changed since it was listed. |
| C6 | A peer adds a tab to, or removes one from, the group between listing and Move Here: refused with the group-changed message. A peer deletes the group: refused with its message. |
| C7 | The active tab in the moved group: the source window shows the next visible tab, or no tab when none is visible. A dirty tab keeps its unsaved text and undo history after switching to the destination session. |
| C8 | A destination window open during the move shows the group last among its groups and expanded; its own collapsed set is otherwise unchanged. |
| C9 | Pinned tabs and single grouped tabs are still refused by the ordinary move (`Unpin or ungroup N tabs to move`). |
| C10 | Cancel paths return to the pane with the group row highlighted and nothing changed; a completed move returns to the editor. |
| C11 | PTY: two sessions, a group of two files in the first; move it from the Tabs pane; switch sessions and find the chip and both tabs. |
| Regression | `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`. |

Mutation check: skip the comparison of the named tabs with the group's
catalog tabs and confirm C6 fails; skip the destination capacity check and
confirm C5 fails.

## Implementation notes and amendments

### The session list

- **Heading.** The list has never shown a count for tabs: its heading there is
  still `Move to session`. For a group it is `Move group Docs · 3 tabs to
  session`. In a narrow window ` to session` goes first, and then the end of the
  name is cut. The tab count always shows.
- **What moves.** The heading, and the tabs that the request names, are the
  group as it was when the list opened. A change that another window makes after
  that is refused, also when this window has seen it already. From the first
  refusal on, the heading and the next attempt follow the group, so trying again
  moves what the heading says. Any refusal does that, not only this one.
- **Double-clicks.** A tab that changes its placement between the two clicks
  makes the second one a first click, as a tab that comes or goes did before.
- **A second click on the button.** Move to Session puts the list under the
  pointer. The second click of a double-click on it could press Move Here, or
  count as a click outside. That click, and each one that follows as quickly,
  now does nothing. This goes for every dialog that a button of the Tabs pane
  opens, and since [stage 08](08_integrated_live_acceptance.md) for whatever a
  click brings up under the pointer.
- **Clicks below the last session** chose the highlighted one, here and in the
  Sessions pane. They now only move the focus to the list.
- **Long refusals.** `Group changed in another window. Try again.` is wider than
  the list in a window of 40 columns and ran into the first session. A notice now
  takes the rows it needs, as long as Back and one session still fit, and is cut
  with `…` otherwise.

### The move

- **What counts as changed.** The tabs must also be in the same order.
- **Which message comes first.** Closing a tab of the group also changes the
  session's `membership`. The group is checked before that, so the message is
  the one about the group and not `Session tabs changed. Retry Move.`
- **Records.** The moved group's record is written after the session records and
  not in its old place. A reader of one session starts at the session's record,
  so a group whose record came before it was not found when the destination was
  the younger session. Any other change to a group's record puts it there too.
- **A group that comes back.** A window keeps its own collapsed flag for a group
  only while the group has the same creation. One that left the session and came
  back between two looks at the catalog therefore starts expanded, like any
  group that arrives.
- **Uncertain writes.** A group move whose write is uncertain waits for its
  receipt, as a move of tabs does, and reports the name the group then has.

### Afterwards

- **Report while a file loads.** When the tab shown next is still loading, the
  message that ends its load does not replace the report.

### For later stages

- `open_group_move(pane, group)` in `app::sessions` opens the session list for a
  group and comes back to `pane` when it is cancelled. Stage 07 can call it for a
  group row's menu.

## Validation record

Status: implemented on `stage/group_move` at `0.4.0-dev.6` (`ede --version`
reports `ede 0.4.0-dev.6`). The live checks are in
[stage 08](08_integrated_live_acceptance.md#validation-record).

Tests are inline in the file they test. `registry` below is
`recovery::catalog::registry::movement`, `names` is `recovery::catalog::groups`,
`move` is `editor::shared::movement`, `list` is `app::sessions`, `tabs` is
`app::tabs` and `draw` is `ui::tabs`.

| Check | Evidence |
| --- | --- |
| C1 | `tabs`: `a_row_has_exactly_the_buttons_that_apply`, `a_selection_has_exactly_the_buttons_that_apply`; `draw`: `narrow_panes_use_short_labels`, `buttons_have_role_colors_and_a_focus_order`; `list`: `a_group_moves_from_its_row`, `a_narrow_heading_keeps_the_tab_count`. |
| C2 | `registry`: `a_group_moves_as_a_whole`, `a_group_moves_to_an_older_and_a_newer_session`, `an_uncertain_group_move_is_resolved_by_its_receipt`; `move`: `a_group_moves_with_its_unsaved_tabs` (relaunch), `an_uncertain_group_move_is_reported`. |
| C3 | `names`: `an_arriving_name_is_free_and_fits`; `registry`: `an_arriving_group_gets_a_free_name`; `move`: `a_group_moves_with_its_unsaved_tabs`. |
| C4 | `registry`: `an_arriving_group_gets_a_free_color`. |
| C5 | `registry`: `a_blocked_group_move_changes_nothing`; `move`: `a_live_stream_keeps_its_group`; `runtime`: `a_refused_group_move_keeps_the_session_list` (the editor is busy). |
| C6 | `registry`: `a_changed_group_is_not_moved`; `move`: `a_group_changed_meanwhile_is_not_moved`; `list`: `a_refused_group_move_takes_up_the_changed_group`, `a_double_click_does_not_span_a_change_of_the_group`, `a_long_refusal_leaves_the_sessions_readable`. |
| C7 | `move`: `a_visible_tab_is_shown_after_a_group_move`, `a_group_moves_with_its_unsaved_tabs` (text and undo history), `the_report_outlasts_a_load`. |
| C8 | `move`: `a_group_arrives_expanded_in_another_window`. |
| C9 | `registry`: `pinned_and_grouped_tabs_do_not_move`; `tabs`: `a_mixed_selection_is_not_moved`. |
| C10 | `list`: `a_cancelled_group_move_returns_to_its_row`, `a_group_moves_from_its_row`, `only_a_choice_moves_the_group`; `tabs`: `repeated_clicks_stay_out_of_what_a_button_opens`. |
| C11 | `tests/terminal.rs`: `a_group_moves_to_another_session`. |
| Regression | `cargo fmt --check`, clippy without warnings, and the workspace tests with 256 file descriptors pass on Linux. |

Mutation checks, each on an isolated copy. The named test fails:

| Mutation | Fails |
| --- | --- |
| The group's tabs are not compared with the named ones | C6, `a_changed_group_is_not_moved`, `a_group_changed_meanwhile_is_not_moved` |
| Only their number is compared | C6, `a_changed_group_is_not_moved` |
| The destination's capacity is not checked | C5, `a_blocked_group_move_changes_nothing` |
| The group's record stays in its old place | C2, `a_group_moves_to_an_older_and_a_newer_session` |
| The group keeps its old creation | C2, `a_group_moves_as_a_whole` |
| The saved collapsed flag stays | C2, `a_group_moves_as_a_whole` |
| A returning group is matched by its ID only | C8, `a_group_arrives_expanded_in_another_window` |
| Names are compared with their case | C3, `an_arriving_group_gets_a_free_name` |
| A long name is cut to only one of the two limits | C3, `an_arriving_name_is_free_and_fits` |
| The color always stays | C4, `an_arriving_group_gets_a_free_color` |
| A new color is always drawn | C2, `a_group_moves_as_a_whole` |
| A tab of a group can move without it | C9, `pinned_and_grouped_tabs_do_not_move` |
| The button is there without a session | C1, `a_row_has_exactly_the_buttons_that_apply` |
| The list follows the group before a refusal | C6, `a_refused_group_move_takes_up_the_changed_group` |
| The list never follows the group | C6, `a_refused_group_move_takes_up_the_changed_group` |
| A tab that this window saw leave is reported as for tabs | C6, `a_group_changed_meanwhile_is_not_moved` |
| A tab of a collapsed group can be shown next | C7, `a_visible_tab_is_shown_after_a_group_move` |
| The end of a load replaces the report | C7, `the_report_outlasts_a_load` |
| The new name is not reported | C3, `a_group_moves_with_its_unsaved_tabs` |
| The heading is never cut | C1, `a_narrow_heading_keeps_the_tab_count` |
| A change of placement does not start a double-click over | C6, `a_double_click_does_not_span_a_change_of_the_group` |
| A second click on the button reaches the list | C10, `only_a_choice_moves_the_group` |
| A third quick click reaches the list | C10, `repeated_clicks_stay_out_of_what_a_button_opens` |
| A later click, or one elsewhere or after a key, is ignored too | C10, `repeated_clicks_stay_out_of_what_a_button_opens` |
| Only the session list ignores the second click | C10, `repeated_clicks_stay_out_of_what_a_button_opens` |
| A click below the last session chooses one | C10, `only_a_choice_moves_the_group` |
| A refusal that is cut does not end in `…` | C6, `a_long_refusal_leaves_the_sessions_readable` |
| A refusal has one row, whatever its length | C6, `a_long_refusal_leaves_the_sessions_readable` |
