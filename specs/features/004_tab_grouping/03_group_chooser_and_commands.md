# 03 — Group chooser and tab commands

Stage version `0.4.0-dev.3`. Base `feat/tab-grouping` with stages 01–02
merged. Implementation branch `stage/tab_commands` when authorized.

## Outcome

From **Menu → Tabs**, the user can add the active tab to an existing or a new
group through a chooser dialog, remove it from its group, and close the tabs
of its section to the left or right of it. Groups can therefore be created,
joined and left by keyboard alone. Grouped tabs still look like ordinary headings until
stage 04; their order in the strip shows the grouping.

## Commands

All four are in **Menu → Tabs** after **Pin / Unpin Tab**, have no default
key, are bindable in the `global` context, act on the active tab, and are
added to the README's command table.

| Command | Label | On the active tab |
| --- | --- | --- |
| `add_tab_to_group` | Add Tab to Group | Opens the chooser for it. A pinned tab reports `Unpin NAME before adding it to a group.` |
| `remove_tab_from_group` | Remove Tab from Group | Ungroups it: it becomes the first ungrouped tab and stays active. Status `Removed NAME from GROUP`. A tab outside a group reports `NAME is not in a group.` |
| `close_tabs_to_left` | Close Tabs to the Left | See [Close Tabs to the Left and Right](#close-tabs-to-the-left-and-right). |
| `close_tabs_to_right` | Close Tabs to the Right | Same, to the right. |

A private comparison tab and a window without a session get the stage 02
refusals from the first two commands. The two that close tabs work there as
well ([stage 08](08_integrated_live_acceptance.md#decisions)). With no tab
shown the commands do nothing.

## Group chooser

A modal dialog that takes a list of target tabs and the place to return to.
This stage opens it for the active tab from the editor; stages 05 and 07 open
it for the Tabs pane's target and for a context menu's tab.

```text
┌ Add 2 tabs to a group ───────────────────────────────┐
│                                                      │
│    Docs                                      2 tabs  │
│    Build                                     3 tabs  │
│ > + New Group                                        │
│                                                      │
│ Name [Research______________________]                │
│      Gets a random color:  Research                  │
│                                                      │
│[Cancel]                                  [Add Here]  │
│                                                      │
└ Enter to add · Esc to cancel ────────────────────────┘
```

- **Title.** `Add NAME to a group` for one tab, the name clipped with `…`;
  `Add N tabs to a group` for several.
- **List.** One row per group of the session in display order, except a
  group that already holds every target tab. A row shows the group's chip
  (its name, bold black on its color) and, right-aligned and dim, `N tabs` or
  `1 tab`. The last row is `+ New Group` in green. The list scrolls when it
  does not fit, keeping the highlighted row in view; `+ New Group` scrolls
  with it.
- **Highlight.** The `>` marker and highlight bar of the Sessions list. The
  first group row is highlighted when the dialog opens, or `+ New Group` when
  no group is listed.
- **Name field.** Part of the list's focus stop, not a stop of its own. It
  is active only while `+ New Group` is highlighted and the list has focus:
  the caret is in the field, text keys edit the name, and Up and Down still
  move the list highlight. On any other row the field and the line under it
  are dim, typed text is ignored, and the text typed earlier is kept.
  Clicking the field highlights `+ New Group` and focuses the list.
- **Color line.** Under the field: `Gets a random color:` and a chip preview
  of the typed name (`New Group` while the field is empty) in the candidate
  color, one of the [eight group colors](overview.md#tab-strip). The
  candidate is drawn once, when the dialog opens, with `pick_color` over the
  groups this window knows. The registry uses it when it is still free
  ([stage 02](02_placement_model.md#transactions)).
- **Errors.** A name the validation refuses shows its message in red in place
  of the color line and keeps the dialog open. Editing the name restores the
  color line. Names are checked when Add is pressed, against this window's
  view first and by the registry again.
- **Add.** Enter, **Add Here**, or a double-click on a group row adds the
  targets to the highlighted group, or creates the named group and adds them.
  While the request is in flight the dialog accepts no second Add. On success
  it closes, returns to where it was opened, and the status row says `Added
  NAME to GROUP`, `Added N tabs to GROUP`, or `Created GROUP with NAME` /
  `Created GROUP with N tabs`.
- **Cancel.** Escape, **Cancel** or a click outside closes it with no change.
- **Focus order.** List (with the Name field), **Cancel**, **Add Here**.
- **Size.** 56 cells wide and as tall as its rows need, within the window;
  in a narrower or shorter window it shrinks like the Sessions dialog, the
  list giving up rows first. The color line is dropped before the list falls
  below two rows.

While the dialog is open it follows the session:

- Groups created, renamed or deleted in another window update the list. The
  highlight follows its group by ID, or moves to the nearest row when the
  group is gone.
- A target tab closed or moved away elsewhere leaves the target list and the
  title. When no target is left the dialog closes with `Tabs changed in
  another window.`
- `That group no longer exists. Choose again.` from the registry is shown in
  place of the color line and the list is refreshed. Every other refusal
  (`Tabs changed in another window. Try again.`, a target pinned meanwhile)
  closes the dialog and goes to the status row.
- A target tab pinned in another window while the dialog is open leaves the
  target list like a closed one.
- An uncertain catalog write is resolved by the registry's receipt before
  the dialog is answered ([stage 02](02_placement_model.md#transactions));
  the dialog shows the committed result or the error.

## Close Tabs to the Left and Right

- **Which tabs.** Only tabs of the target's own section
  ([overview decision 33](overview.md#decisions)). From a grouped tab, the
  tabs of that group before it (Left) or after it (Right) in display order,
  whether the group is shown or collapsed. From an ungrouped tab, the
  ungrouped tabs before or after it; private comparison tabs sit among the
  ungrouped tabs and count as ungrouped, as targets and in the range. Tabs
  of other sections are never closed, so no pinned tab is ever closed.
- **Pinned target.** The commands do not apply to a pinned tab. They report
  `Close Tabs to the Left and Right do not apply to pinned tabs.` and close
  nothing. Menus leave the items out (stage 07). Several pinned tabs are
  closed with Multi Select or Close Pinned in the Tabs pane (stage 05).
- **Empty.** With nothing to close the command reports `No tabs to close on
  the left.` or `No tabs to close on the right.` Menus hide the item instead
  (stage 07).
- **How.** The tabs close through the existing batch close: in display order,
  with the normal checks; an unsaved tab asks Save / Discard / Cancel with
  progress such as `Close 2 of 5`; Cancel stops there and that tab and the
  later ones stay open; a failed save shows its error and stops. A tab that
  another window keeps, by its unsaved work or as its live or remote tab, stays
  open and does not stop the others. An alert names it at the end; when the
  batch stops before, or the user has begun something else by then, the status
  row does (stage 08).
- **Moved meanwhile.** The tabs to close are fixed when the batch begins,
  and each tab's placement is checked again at its turn. A tab that another
  window moved out of the target's section after the batch began (pinned,
  grouped, ungrouped or put into another group) is skipped and stays open. A
  tab that joined the section after the batch began is not closed.
- **Where it ends.** A batch started from the editor returns to the editor,
  not to the Tabs pane. The active tab is unchanged when it survives. When
  it was closed, the window shows the target tab if it is visible, and
  otherwise a visible tab chosen as after any close. (In this stage the
  target is the active tab and always survives; stage 07 adds other
  targets.) The target stays in its section, so these commands never empty
  a group.
- The status row reports the count, as the batch close does today.

## Acceptance and checks

| Check | Criterion |
| --- | --- |
| C1 | `add_tab_to_group` from the Actions menu and from a user binding opens the chooser titled for the active tab; a pinned tab, a private comparison tab and a window without a session report their messages and open nothing. |
| C2 | Layout at 100×26, 60×17 and the minimum window: rows, chip colors, `N tabs`, `+ New Group`, field, color line, buttons and bottom border are where the mockup puts them; the list scrolls with twelve groups. |
| C3 | Keyboard: Up and Down move the highlight, text goes to the field only on `+ New Group`, Tab and Shift+Tab follow the focus order, Enter adds, Escape cancels with no change. |
| C4 | Mouse: click highlights, double-click on a group adds, clicking the field highlights `+ New Group`, a click outside cancels. |
| C5 | Joining an existing group and creating a new one both leave the tab at the end of the group, show the status text, and appear in a second window. A grouped tab can move to another group, and its old group is deleted when emptied. The group that already holds the tab is not listed. |
| C6 | Every name error is shown under the field and the dialog stays; editing clears it. A name taken by another window between open and Add is refused by the registry and shown the same way. |
| C7 | The candidate color is free in the session, is shown in the preview, and is the color the created group has. When another window takes it first, the group gets a different free color. |
| C8 | Following the session: a peer deleting the highlighted group, renaming a group and closing the target tab each update the open dialog as specified. |
| C9 | `remove_tab_from_group` ungroups, places the tab first among ungrouped, keeps it active and deletes an emptied group; outside a group it reports its message. |
| C10 | Close Tabs to the Left and Right close exactly the specified tabs for an ungrouped target and for a grouped target in an expanded and in a collapsed group; every tab of another section survives, pinned tabs included; a comparison tab among the ungrouped tabs is closed from an ungrouped target and survives from a grouped one; a pinned target reports its message and closes nothing; empty sides report their message. |
| C11 | An unsaved tab in the range prompts with progress; Cancel keeps it and the later ones; the batch returns to the editor with the target still active. Controlled ordering: another window pins one tab in the range and moves another into a different group after the batch has started and before their turns; both are skipped, and a tab that joined the section meanwhile is not closed. |
| C12 | PTY: open four files, add two to a new group through the chooser by keyboard, see the grouped pair first in the strip, close tabs to the right of the first grouped tab, see that only the second grouped tab closed, relaunch, and find the group restored with one tab and both ungrouped tabs. |
| Regression | `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`. The README keymap-table test passes with the new commands. |

Mutation checks: include the tabs of other sections in the Left and Right
range and confirm C10 fails; bypass the unsaved-changes guard for the batch and confirm C11
fails; drop the placement re-check at a tab's turn and confirm the ordering
test in C11 fails.

Live checks pending for stage 08: chip preview colors on dark and light
themes; wide-character group names in the field and the list.

## Implementation notes and amendments

No requirement changed.

### Chooser

- **Errors.** An error that is wider than the room beside the name field
  starts further left on its line. When the window is so short that the color
  line is dropped, the bottom border shows the error.
- **What keeps the dialog open.** The registry's refusals of a name and of a
  group that is gone, and failures that are not about placement, such as a
  busy editor or a failed write. Every other refusal closes it and goes to
  the status row.
- **Canceled in time.** The request carries a gate. Cancel closes the dialog
  only while the coordinator has not started on the request, and then nothing
  changes. After that the dialog waits for the answer.

### Close Tabs to the Left and Right

- **Without a session** they reported `Pins and groups need a session.` like
  the other commands of this stage. Since stage 08 they close tabs there too, as
  the context menu does.
- **When a tab's place is checked.** The coordinator reads the catalog anew
  at the tab's turn, so it does not depend on the window's last observation. A
  tab that moves while its own unsaved prompt is open is kept as well, once
  the window has observed the move.
- **Count.** The status row says `Closed N tabs` for the tabs that did close.
  A tab that leaves the session in the moment between its approval and its
  removal can be counted too, since the window no longer has it. When every
  tab of the range was skipped it says `Tabs changed in another window.` The
  batch close of the Tabs pane returns to the pane and reports no count, as
  before.
- **Settings.** At 40 columns the two labels are cut to the same text, so the
  shortcut list in Settings names them `Close left tabs` and `Close right
  tabs`.

### For later stages

- `open_group_chooser(tabs, back)` in `app::groups` opens the dialog for any
  number of tabs, and `back` is the pane to return to. Stage 05 passes the
  Tabs pane and stage 07 a context menu's tab; this stage passes `None`, the
  editor.
- `start_tab_close(tabs, section)` runs both batches. With a section it
  returns to the editor, counts, and skips tabs that left the section; with
  `None` it is the Tabs pane's batch. Showing the target when the active tab
  was closed is left to stage 07, which adds other targets.
- `TabSummary::shared` says whether the catalog knows the tab. A tab without
  a row, such as a comparison, cannot be pinned or grouped.
- `ui::groups` has `GROUP_COLORS` and `chip_style` for chips, both still
  private to it.
- Still without a sender, each with an `expect(dead_code)`: `Dissolve`,
  `RenameGroup`, `Collapse` and `Section`.

## Validation record

Status: implemented on `stage/tab_commands` at `0.4.0-dev.3` (`ede --version`
reports `ede 0.4.0-dev.3`). The live checks are in
[stage 08](08_integrated_live_acceptance.md#validation-record).

Tests are inline in the file they test. `groups` below is `app::groups` and
`windows` is `editor::shared::placement`, whose tests run the commands through
the terminal state and a real coordinator and catalog.

| Check | Evidence |
| --- | --- |
| C1 | `groups`: `the_commands_run_from_the_menu_and_a_user_binding`, `a_command_that_does_not_apply_says_why`. |
| C2 | `groups`: `the_dialog_matches_the_mockup`, `the_dialog_shrinks_with_the_window` (twelve groups; 60×17 and the minimum window), `long_names_are_clipped`. |
| C3 | `groups`: `the_keyboard_drives_the_dialog`, `a_paste_fills_the_name`. |
| C4 | `groups`: `the_mouse_drives_the_dialog`. |
| C5 | `windows`: `groups_are_made_and_left_by_command`; `groups`: `a_group_that_holds_the_tabs_is_not_listed`, `adding_waits_for_the_answer`. |
| C6 | `groups`: `a_refused_name_is_explained`; `windows`: `a_name_or_color_taken_meanwhile_is_noticed`. |
| C7 | `groups`: `adding_waits_for_the_answer`; `windows`: `a_name_or_color_taken_meanwhile_is_noticed`. |
| C8 | `groups`: `the_dialog_follows_the_session`, `a_deleted_group_is_reported_in_the_dialog`; `windows`: `a_waiting_dialog_gets_one_answer`. |
| C9 | `windows`: `groups_are_made_and_left_by_command`; `groups`: `a_command_that_does_not_apply_says_why`. |
| C10 | `windows`: `closing_beside_a_tab_closes_only_its_section`; `groups`: `closing_beside_a_tab_stays_in_its_section`, `a_command_that_does_not_apply_says_why`. |
| C11 | `windows`: `a_batch_asks_about_unsaved_tabs`, `a_batch_skips_tabs_that_left_the_section`, `a_tab_that_moves_during_its_prompt_is_kept`, `an_approved_tab_that_moves_is_kept`, `a_stream_tab_in_a_batch_is_counted`; `groups`: `a_section_batch_ends_in_the_editor`. |
| C12 | `tests/terminal.rs`: `a_group_made_from_the_menu_is_closed_beside_and_restored`. |

`runtime`: `a_refused_group_change_is_answered_to_the_chooser` covers an Add
that a busy editor does not take.

Mutation checks, each on an isolated copy. The named test fails:

| Mutation | Fails |
| --- | --- |
| Other sections in the Left and Right range | C10, both tests |
| No unsaved-changes guard for the batch | C11, `a_batch_asks_about_unsaved_tabs` |
| No placement check at a tab's turn | C11, `a_batch_skips_tabs_that_left_the_section` |
| No placement check after a tab's prompt | C11, `a_tab_that_moves_during_its_prompt_is_kept` |
| A canceled request still changes the group | `a_waiting_dialog_gets_one_answer` |
| Every refusal closes the dialog | C6, `a_name_or_color_taken_meanwhile_is_noticed` |
| The dialog ignores changes in the session | C8, both `groups` tests |
| A second Add while one is in flight | C5, `adding_waits_for_the_answer` |
| No name check in the window | C6, `a_refused_name_is_explained` |
| A closed stream tab is not counted | C11, `a_stream_tab_in_a_batch_is_counted` |
| An approved tab that stays open is counted | C11, `an_approved_tab_that_moves_is_kept` |

Linux container (Rust 1.100.0): `cargo fmt --check`, `cargo clippy
--workspace --all-targets --locked -- -D warnings` and `cargo test --workspace
--locked` with `ulimit -Sn 256` pass.

### Review

One independent review pass per `REVIEW.md` found no defect that puts data at
risk and no requirement left out. It found that a stream tab closed by a batch
was missing from the count, and that the test for skipped tabs passed without
the placement check at a tab's turn. Both are fixed: the count has a test, and
the skipped tab now has unsaved edits and must not ask about them. A second
pass over the fixes confirmed them, repeated every mutation above but the last,
and asked for the test that mutation fails.

Pending for stage 08: chip preview colors on dark and light themes, and
wide-character group names in the field and the list.
