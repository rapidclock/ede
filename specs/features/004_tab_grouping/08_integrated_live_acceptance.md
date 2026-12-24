# 08 — Integrated live acceptance

Stage version `0.4.0-dev.8`, `0.4.0-dev.10` for the corrections after stage 09,
then `0.4.0` at finalization. Base `feat/tab-grouping` with stages 01–07 merged.
Implementation branch `stage/tab_grouping_acceptance` when authorized.

## Outcome

The complete feature is verified on one candidate revision in real terminals
with native mouse and keyboard input, across windows, across a restart and
against the previous release. The README describes the whole feature.
Defects and small refinements found during acceptance are fixed in this
stage and recorded below. After the final review and the user's approval the
version becomes `0.4.0`; the user merges `feat/tab-grouping` into `main`.

## Environments

- macOS host: Terminal.app with mouse reporting on, and iTerm2 if available.
  One dark and one light profile.
- Ubuntu in the local UTM guest: Ptyxis, with one dark and one light
  palette. These checks are run by the user or the user's local session;
  record who ran each.
- tmux on either platform.
- An `ede 0.3.2` binary built from `main` at `0956474` for the cross-version
  checks.
- Isolated `EDE_STATE_DIR` and fixture files created by a script kept in the
  stage notes: 150 small source files in three languages, two files with
  wide-character names, one large file, and a second profile directory.

## Live scenarios

| Check | Behavior to exercise on both platforms |
| --- | --- |
| A1 | Open 150 files. Scroll the strip by wheel and arrows through three-digit counts. Switch, edit and save at both ends. Open a 151st and read the refusal. Visit three full sessions in one window. |
| A2 | Pin tabs from the Actions menu, a context menu and the Tabs pane. Pinned headings stay while the rest scrolls. Pin until the area reaches half the strip and the `▪+N` slot appears; click it. Resize the window from 120 to 40 columns and back. |
| A3 | Create groups from the chooser by keyboard and by mouse. Check name errors, the color preview and that eight groups get eight colors. Read every color under bold black text on the dark and the light profile; note any shade that should change. |
| A4 | Collapse and expand by clicking chips. Expanding keeps the active tab, also when its heading leaves the view. Collapse the active tab's group with and without another visible tab; reach the empty screen; recover with Open File, New Scratch and the Tabs pane. F7 and F8 over collapsed groups. |
| A5 | Every route that activates a tab in a collapsed group: Tabs pane, folder panel, Open of an open file, a search result, Find Next wrapping into another tab. |
| A6 | Tabs pane, Multi Select off: each row type's buttons, Details, Enter and double-click, Rename Group, Ungroup All, Close Group, Unpin All, Close Pinned. With a short and a long list, at 24 rows and at 40×8. |
| A7 | Tabs pane, Multi Select on: checking by Space, Enter and click; group boxes; Select All and Clear Selection; each button's appearance rule; the mixed-selection Move refusal; a cancelled Close returning with boxes kept; the checked-tabs context menu. |
| A8 | Context menus by right-click on pinned headings, headings, `×` and chips, and by Shift+F10 in the pane. Close Tabs to the Left and Right from a grouped and from an ungrouped tab with unsaved tabs in range, cancelling midway; tabs of other sections stay open, and the items are absent on a pinned tab. |
| A9 | Move a group to another session: plain, with a name collision, into a nearly full session (refused), and with an unsaved tab. Confirm single grouped tabs and pinned tabs cannot move. Close Session with Move All from a session with pinned and grouped scratches. |
| A10 | Two windows on one session: pin, group, rename, ungroup, close and move in one while typing in the other. The other window keeps its caret, unsaved text and collapsed groups, and shows the change within a poll. Then collapse different groups in each and quit both; relaunch and read the starting state. |
| A11 | Quit and relaunch with pins, groups, a collapsed group, scratches in groups, a remote tab in a group and a pinned stdin tab. Everything except the stdin tab returns. |
| A12 | Cross-version, one after the other: `0.3.2` opens a `0.4.0` profile that has no pins, no groups and at most 64 tabs per session, and `0.4.0` opens it again unharmed. `0.3.2` refuses a profile with a pinned tab, with a group, and with 65 tabs, reports it, and leaves the files byte-identical. `0.4.0` opens a profile last written by `0.3.2`. |
| A16 | Cross-version, at the same time: a `0.3.2` window with unsaved text and a scratch is left open while a `0.4.0` window pins a tab, then creates a group, then opens a 65th tab. Record what the old window reports, that its text stays in memory and can be saved to files, that nothing in the profile is damaged, and that it works again once the pin, group or extra tab is gone or it is restarted with `0.4.0`. A `config.toml` that binds the new commands: record how `0.3.2` treats it. |
| A13 | Mouse capture off: every action remains reachable from the Actions menu, bindings and the Tabs pane. |
| A14 | Folder session: the folder panel beside a strip with pins and groups at 80 columns; opening a file from the panel into a session with collapsed groups. |
| A15 | Glyphs: `▪`, `║`, `▸`, `▾`, `━`, `├─`, `└─` are one cell wide and aligned in each terminal's default font and in tmux. |

## Performance

With 150 tabs in ten groups and eight pinned tabs, measured on the CI Linux
runner class and on the macOS host:

- Strip layout and a full frame stay within the frame budget the existing
  terminal tests enforce.
- Opening the Tabs pane, toggling Multi Select and Select All respond without
  a visible stall.
- A placement transaction and the peer's reconcile complete within one poll
  interval.
- The memory-capped benchmarks pass unchanged.

Record the numbers. A regression against the same measurement on `0.3.2` at
64 tabs is investigated, not waived.

## README

Review the README as a whole against the built feature: the tab strip and
Tabs pane sections, the command and keymap tables, the session and move
sections, limits (150 tabs), that a group holding a live stream cannot
move, and a note on profiles and older versions: quit windows of older
versions before using pins, groups or more than 64 tabs, what an older
version does with such a profile, and what it does with a configuration
that binds the new commands. It stays self-contained, with no references to
specifications or stages.

## Regression and handoff

- `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`
  and `cargo test --workspace --locked` on Linux and macOS, with
  `ulimit -Sn 256`.
- Independent review of the integrated feature under
  [REVIEW.md](../../../REVIEW.md), with this overview and every stage as the
  requirements.
- A requirement-by-requirement trace: each numbered requirement, each rule in
  the overview's interaction design and each decision is matched to the test
  or live check that shows it. Anything unmatched is implemented or tested
  before finalization, not removed from the specification.
- Record revision, terminal, inputs, visible results and any blocked case.
- Finalize `0.4.0` in `Cargo.toml` and `Cargo.lock` only after the review
  and the user's explicit approval.

## Implementation notes and amendments

### Fixtures

`fixtures.sh` builds everything the live checks use: an isolated profile and
configuration, a second pair of both, and the files. It is POSIX `sh` and
`shellcheck` finds nothing.

```sh
#!/bin/sh
# Tab grouping live-acceptance fixtures. Usage: sh fixtures.sh [ROOT]
# Creates ROOT (default /tmp/ede-tabs) with two isolated profiles and the
# files to open, and prints the env to export. Safe to rerun: it starts fresh.
# ROOT must be absent, empty, or an earlier run's tree (it holds the marker
# file .ede-tabs); any other directory is refused, never removed.
set -eu
ROOT=${1:-/tmp/ede-tabs}
MARKER="$ROOT/.ede-tabs"
if [ -e "$ROOT" ] || [ -L "$ROOT" ]; then
    if [ -f "$MARKER" ] && [ ! -L "$ROOT" ]; then
        rm -rf "$ROOT"
    elif [ -d "$ROOT" ] && [ ! -L "$ROOT" ] && [ -z "$(ls -A "$ROOT")" ]; then
        rmdir "$ROOT"
    else
        echo "fixtures.sh: $ROOT exists and is not an earlier fixture tree; refusing" >&2
        exit 1
    fi
fi
mkdir -p "$ROOT"
: > "$MARKER"
# Two profiles: the second is for the cross-version checks.
mkdir -p "$ROOT/state" "$ROOT/config" "$ROOT/state2" "$ROOT/config2"
chmod 700 "$ROOT/state" "$ROOT/state2"
# 150 small source files in three languages, and one more for the refusal.
F="$ROOT/files"
mkdir -p "$F" "$ROOT/more"
i=1
while [ $i -le 50 ]; do
    n=$(printf '%03d' $i)
    printf '// needle %s\nfn main() {\n    println!("%s");\n}\n' "$n" "$n" > "$F/r$n.rs"
    printf '# needle %s\ndef main() -> None:\n    print("%s")\n' "$n" "$n" > "$F/p$n.py"
    # shellcheck disable=SC2016 # The backticks are Markdown.
    printf '# needle %s\n\nSome *text* and `code`.\n' "$n" > "$F/m$n.md"
    i=$((i + 1))
done
printf 'one too many\n' > "$ROOT/more/extra.txt"
# Two more full sessions for the three-session check.
for s in b c; do
    mkdir -p "$ROOT/more/$s"
    i=1
    while [ $i -le 150 ]; do
        printf 'needle %s %s\n' "$s" "$i" > "$ROOT/more/$s/$s$(printf '%03d' $i).txt"
        i=$((i + 1))
    done
done
# Wide-character names, and one large file (about 180 MiB).
printf 'wide one\n' > "$ROOT/more/日本語のメモ.md"
printf 'wide two\n' > "$ROOT/more/한국어-노트.txt"
awk 'BEGIN { for (i = 1; i <= 3500000; i++) printf "%08d The quick brown fox jumps over the lazy dog.\n", i }' > "$ROOT/more/large.txt"
# A folder session's project.
mkdir -p "$ROOT/proj/src" "$ROOT/proj/docs"
for n in main lib app ui; do printf '// needle %s\n' "$n" > "$ROOT/proj/src/$n.rs"; done
printf '# needle\n' > "$ROOT/proj/docs/notes.md"
echo "export EDE_STATE_DIR=$ROOT/state XDG_CONFIG_HOME=$ROOT/config"
echo "# second profile: EDE_STATE_DIR=$ROOT/state2 XDG_CONFIG_HOME=$ROOT/config2"
echo "# then: ede $F/*"
```

The scenarios open files from `files/`, the 151st from `more/extra.txt`, the
second and third full session from `more/b` and `more/c`, and the folder
session from `proj/`.

### The full-session benchmark

`full_session_benchmark` in `tests/terminal.rs` opens 150 tabs, eight pinned
and ten groups of ten, in two windows, and times each action from the input to
the frame that shows its result. `EDE_BENCH_PLAIN_TABS=64` with
`EDE_BENCH_EDITOR` runs the actions that `0.3.2` has against its binary. The CI
job **Full session with pinned tabs and groups** runs it under the memory cap
of the other benchmarks. It fails when the median of an action in the window
itself reaches 250 ms. The second window looks at the catalog every 250 ms, and
the change with its display has to fit into one more such interval: the
benchmark fails when the fastest sample, which hardly waited for the next look,
reaches 250 ms, or when half of the samples or more reach 500 ms. The test
`a_full_session_with_pins_and_groups_keeps_foreground_budget` replaces the one
of stage 04, which had no pinned tabs.

### README

- The note on older versions now quotes what `0.3.x` says about such a
  profile, says that a running `0.3.x` window saves nothing until the pins,
  groups and extra tabs are gone, and how to get its text out (A16).
- It lists the commands that make `0.3.x` reject a `config.toml`.
- It names the terminals that keep Shift+F10 for themselves, and the bindings
  to use there.
- It says that a tab is pinned, in one group or neither, how names are checked,
  what narrow strips shorten, how the keyboard reaches a chip, and where Move
  All puts the scratches.
- The benchmark is described with the others.

### Corrections after the review of the whole feature

| Found | Now | Test |
| --- | --- | --- |
| A change to pins or groups that the disk did not confirm twice was reported as failed, although every window had it; a second try then said `Tabs changed in another window. Try again.` | The window shows it and says `Created Docs with b. Not confirmed on disk yet: …`. The next change confirms it first. | `a_change_that_stays_uncertain_is_shown_and_reported` |
| The same for collapsed groups said `Collapsed groups were not saved`, though the catalog had them | They count as saved | the same test |
| Another window groups a tab, and before this window has seen that it publishes something for the tab itself (Save As, checkpoint, remote cache): for up to one poll the group was drawn in two pieces | The tab takes its place with the row it gets back | `a_published_row_brings_its_place`, `a_pinned_remote_tab_comes_back_pinned` |
| A box over a wide character that begins one cell to its left lost its border there, in every dialog, most often in the menu over the Tabs pane | The character goes as a whole | `a_menu_over_wide_names_keeps_its_border` |
| Terminal.app on macOS sends Shift with F5 to F12 under the codes of F13 to F20, which `ede` dropped: Shift+F10 did nothing in the Tabs pane and in the folder panel | They are read as Shift with F5 to F12. The Linux console and rxvt use the same codes for other keys with Shift, which did nothing before and now act as these; by default only Shift+F6 and Shift+F10 have an action, and neither changes a file or a tab | `decode_tilde_u_and_focus_sequences` |
| Without a session, the context menu closed the tabs beside a tab and the commands refused | Both close them | `a_command_that_does_not_apply_says_why` |
| iTerm2 shows bold text in the first eight colors in their bright variant, so the text of the highlighted row in the Tabs pane, Sessions and the group chooser was gray on cyan | It is the black of the group chips, which stays black | `rows_use_the_groups_colors` |

A tab closed because of its section keeps that section through a Save As
(`a_save_as_keeps_the_section_of_a_close`). Each guard was broken on purpose
once, and its test failed.

### Quick clicks

Found with a real mouse that clicks quickly:

| Found | Now | Test |
| --- | --- | --- |
| Ptyxis reports the press of only the first three quick clicks in one place, and so does, by its source, every terminal with VTE on GTK 4. Of the fourth and later ones only the release arrives, so an arrow of the strip stopped after three clicks | The input reader adds the press that was left out when three quick clicks came before it. It is dated back from the release by the longest time that the button was held in those three, so that what came up since then is not pressed | `a_quick_click_without_its_press_is_completed`, `a_release_alone_is_a_click_only_after_three_quick_ones`, `a_missed_press_is_dated_by_the_clicks_before`, `a_missed_press_spares_what_came_up_just_before`, `a_missed_press_completes_a_double_click` |
| While the tabs of a session load, their labels change. A change between press and release dropped the click in the strip, and a selection or double-click in the text, and a click beside Find or a menu: for 2 s with 150 tabs, for 1 s with 60, in `0.3.2` as well | A press counts as long as the tabs stay the same and its target keeps its cells | `a_click_survives_changes_to_other_labels`, `a_press_outlives_the_loading_of_other_tabs`, `a_new_layout_is_drawn_before_the_mouse_acts` |

tmux 3.4 drops a release without its press. Inside it Ptyxis therefore still
loses the fourth quick click and those after it, and `ede` cannot know of them.

### The second click of a double-click

The first click of a double-click can open, close or move something, and so put
something else under the pointer. The second click then pressed that. The
acceptance found this first where a click on a chip or an arrow moves the strip:
in 345 of 1,919 toggles of a chip, at every width and place, something else was
under the pointer afterwards, in 44 of them the `×` of a tab. The same was true
of many dialogs that are older than this feature.

One rule in `src/app/clicks.rs` now covers all of them. A left press that follows
the last one within 400 ms and one cell acts only on what was there at that one.
What the first click could bring up for the second one:

| First click | Under the pointer then | Test |
| --- | --- | --- |
| A chip, an arrow of the strip, or a pinned heading | A heading or a `×` | `quick_clicks_spare_what_the_strip_moves_there`, `a_double_click_on_a_heading_closes_nothing` |
| A row of the Tabs pane | A button below it in a small window, which is for that row now | `a_double_click_on_a_row_presses_no_button` |
| A session, a scratch or a row of the folder panel | The same: **Switch**, **Rename**, **Close** or **Move Here**; **Open**, **Retry** or **Discard**; a button of the panel | `a_double_click_on_a_session_presses_no_button`, `a_double_click_on_a_scratch_presses_no_button`, `a_double_click_on_a_row_presses_no_button` (`src/app/folder.rs`) |
| A folder in the path, or the name of a new group | **Open**, **Save** or **Open Folder**, or **Add Here**, for that folder or name | `a_double_click_on_the_path_presses_no_button`, `a_double_click_on_the_name_presses_no_button` |
| **Move Here**, **Add Here**, **Pin**, **Unpin**, **Ungroup**, **Ungroup All**, **Unpin All** or the **OK** of a new name, refused because another window was faster | The same button for another group, row or name | `a_double_click_moves_only_the_group_it_was_on`, `a_double_click_adds_only_to_the_group_it_was_on`, `a_double_click_changes_only_the_row_it_was_on`, `a_double_click_accepts_only_the_name_it_was_for` |
| A button of the pane that a change on the screen cancels | What took its place | `a_canceled_click_keeps_the_next_one_on_its_button`, `a_canceled_second_click_was_on_its_row` |
| **Move to Session** or **Add to Group** | A row or button of the list that it opens | `repeated_clicks_stay_out_of_what_a_button_opens` |
| **Back** in the list of sessions | **Back** in the pane | `a_double_click_on_back_returns_to_the_pane` |
| An item of a menu | A button of the dialog that it opens | `a_double_click_on_an_item_runs_it_once` |
| **Discard All** in Close Session | **Confirm** | `a_double_click_does_not_confirm_discard_all` |
| **Delete** in the folder panel | **Delete Anyway**, and that again for a longer list | `a_double_click_on_delete_only_asks` |
| **Save** or **Discard**, an answer to a conflict, or **Retry** when the recovery files cannot be written | The same button for the next tab, or for the next failure | `a_double_click_answers_one_question` |
| A button of an alert, or beside it | The next alert | `a_double_click_answers_one_alert` |
| A button or row of Settings | One of the page that it opens, or **Remove** for the next key | `a_double_click_spares_what_comes_up_in_settings`, `a_double_click_removes_one_shortcut`, `a_double_click_on_a_step_to_a_shortcut_removes_none` |
| **Open** on a folder | **Open** for the first entry in it | `a_double_click_opens_only_the_folder` |
| **Options** in Find | A scope of the search | `a_double_click_on_finds_options_changes_none` |
| `[+]` of the minimized Find | A place beside Find, which a click there closes | `a_double_click_on_the_minimized_find_keeps_it` |
| **Close** of a dialog | The text, the divider of the folder panel, or Find, which a click beside it closes | `a_double_click_on_close_leaves_the_text_alone`, `a_double_click_on_close_leaves_the_divider`, `a_double_click_on_close_leaves_find_open` |
| Beside a dialog, whose first row is blank | A `×` or **Quit** | `a_double_click_beside_a_dialog_presses_only_what_it_shows` |
| Beside a menu | What the menu covered, a cell off | `a_double_click_beside_a_context_menu_spares_what_it_covered`, `a_double_click_beside_a_menu_spares_the_panel_under_it` |

Quick clicks go on where they are meant to: on an arrow, a chip or a stepper that
stays, on the `×` of one tab after another, on rows, on **Multi Select** and
**Replace**, and beside a closed dialog on the text and the folder panel, which
showed all along (`quick_clicks_turn_multi_select_on_and_off`,
`a_double_click_beside_a_dialog_reaches_the_panel`), and on the divider that a
drag has just moved (`the_divider_can_be_dragged_on_at_once`). For this rule a key,
a paste, the wheel or another button ends the double-click, and what the terminal
reports by itself, such as the focus or a new size, does not
(`other_input_ends_a_double_click`). A double-click that opens a row or selects a
word still needs its two clicks without such a report between them, as before. The
first click on a window in the background is not a problem: in all five Linux
terminals below the report of the focus comes before it.

To see what the rule changes, every cell of 159 states of the window was clicked,
and then quickly each cell around it, at five sizes from 40×8 to 80×14: 4.4 million
pairs. What was there all along loses a quick click only right after a click on a
button that answers a question or changes pins and groups, such as **Pin** and then
**Close** beside it at 40×8, and, when it is a button for a row, a step or a field,
right after a click on that.

Two limits remain. Both only make quick clicks on a `×` close one tab more, which
is what they do anyway: a click on a `×` that another window's change cancels,
and a click whose press Ptyxis left out and that was held longer than the three
before it.

### Corrections after the second review of the whole feature

Made after pull request 68 was merged, in `0.4.0-dev.10`. Two reviewers read the
whole feature once more, and each let random actions run: one with two and three
windows on one profile, on a disk that fails now and then, the other in one window
with keys, clicks, changes by another window and sizes from 30×5 to 200×60. They
found:

| Found | Now | Test |
| --- | --- | --- |
| A tab was closed and the disk refused twice to confirm that. The tab stayed although its row was gone, and could be neither stored nor closed again. No later scratch was stored, and Quit did not end | The tab goes, and the window says `Closed a. Not confirmed on disk yet: …` | `a_close_that_stays_uncertain_holds_up_nothing` |
| One scratch that cannot be stored kept those behind it from being stored | Checkpoints take turns | `a_failing_checkpoint_lets_the_others_go_on` |
| After the same double refusal, other changes counted as failed although every window had them: a tab that was opened, the cached copy of a download, **Save As** of a URL tab, and an overflow scratch that was opened, discarded or saved on its own | They are made, and the window says what is not confirmed yet | `a_tab_that_stays_uncertain_opens_once`, `a_local_copy_that_stays_uncertain_takes_the_tab`, `an_answer_that_stays_uncertain_is_made_and_reported`, `save_individually_restores_retained_and_reports_unloadable` |
| Another window saved a scratch as a file. When this window did anything with the scratch before it had loaded the file, its tab stayed at `Could not open shared tab: No such file or directory` | The tab loads the file that its row names | `a_scratch_that_a_peer_saves_loads_its_file` |
| A window whose memory for open tabs is used up had no room for a tab that another window opened. It then followed nothing of the session any more, and showed an alert each time it looked | It says once that not every tab of the session fits, follows everything else, and takes the tab in when there is room | `a_window_without_room_says_so_once_and_follows_the_rest` |
| Tabs that Move All brought into the session on the screen were at the place of the window's own list until the next change | They are where every other window shows them | `move_all_into_the_shown_session_keeps_its_order` |
| The key for the context menu opened the menu of the tab being left while another one came to the front | It does nothing until that one is there, like the other commands for the active tab | `the_command_opens_the_active_tabs_menu_below_its_heading` |
| The context menu of the folder panel was partly outside a window that became smaller while it was open | It is whole and inside | `the_context_menu_stays_inside_a_smaller_window` |

The reviewers' sequences that failed before pass now, and so do 173 new ones with
two and three windows and 56,000 random steps in one window.

Two more reviewers then read the result together with stage 09, one the editor's
side, one the window's side, the tests and the documents. They found no way in
which this release loses text that `0.3.2` keeps, and:

| Found | Now | Test |
| --- | --- | --- |
| The double refusal of the disk still counted as a failure after **Save As** of a scratch, **New Session**, **Open Folder**, a rename, a switch of sessions and a start with a file. After the Save As, nothing in the window was stored until that tab was saved again; New Session gave a second session when it was tried again | They are made, and the window says what is not confirmed yet. A new session needs no such word: attaching to it reads the catalog, which confirms it | `a_save_as_that_stays_uncertain_holds_up_nothing`, `a_session_change_that_stays_uncertain_is_made` |
| A tab whose close failed between the catalog and the window's own state file stayed without a row, and could not be closed again | It is closed | `a_close_does_not_depend_on_the_windows_state_file` |
| Any window could close a running Stdin tab of another window without a question, and its text was gone, as in `0.3.2` | Only the window that reads a stream closes its tab, as for **Close Session**; the others say `Another window has the text of Stdin. Close it in that window.` This holds for a followed file and a URL tab as well | `a_live_stream_is_closed_in_its_own_window`, `a_stream_row_is_removed_by_its_window` |
| A tab that had no room in a window came only when a tab of that window went, not when memory came free otherwise | It comes as soon as there is room | `a_window_without_room_says_so_once_and_follows_the_rest` |
| `Pinned a.txt` and the other results of pins, groups and group moves were messages of the shown tab. In a followed file they went within a tenth of a second; in another one they stayed after they had stopped being true | They are notices as in stage 09, and stay until the next key or click | `a_notice_outlasts_the_updates_of_a_followed_file`, `the_report_outlasts_a_load` |
| News that came during a paste or a wait for a save was lost when a routine message followed it before the row was free, although stage 09 says otherwise | It is shown afterwards | `news_without_a_frame_is_shown_after_all` |
| Three tests failed when the machine stood still for a moment | They wait for what they need | `search_window_jumps_to_another_unsaved_tab`, `tab_strip_closes_inactive_tab_by_id`, `a_refused_save_of_collapsed_groups_is_retried` |

One more reviewer read these corrections, and random actions ran on the result
again. No text and no tab was lost, and:

| Found | Now | Test |
| --- | --- | --- |
| A window without room for a tab of the session read the whole catalog four times a second to see whether it had room by then, and without a pause while **Sessions** was open | It reads the catalog when there is room | `a_window_without_room_says_so_once_and_follows_the_rest` |
| Closing several tabs stopped at one that another window keeps, by its unsaved work or as its stream. The next try stopped there at once and closed nothing | The others are closed, and an alert says what is still open: `Another window keeps 2 tabs open: Stdin, c. Save or close them in that window.` | `a_batch_goes_on_past_what_another_window_keeps`, `a_batch_names_the_tabs_that_another_window_keeps` |
| Why a pin had failed stayed the message of the shown tab. It came back after the pin had worked, with the next key. The same went for groups, other sessions and a close | It is told in an alert and, until the next key or click, in the status row | `a_refused_change_is_not_the_message_of_a_tab` |
| `Not confirmed on disk yet` was said although the window had read the catalog since, which confirms it. After a **Save As** during which the user typed on it was not said | It is said when it is true | `a_session_change_that_stays_uncertain_is_made`, `a_change_that_stays_uncertain_is_shown_and_reported`, `an_answer_that_stays_uncertain_is_made_and_reported`, `a_save_as_that_stays_uncertain_says_so_after_typing` |
| The full-session test passed when the first highlighting of every tab came too late | One tab in ten may need a second try | `a_full_session_of_highlighted_tabs_keeps_foreground_budget` |
| When the disk did not confirm the file of a **Save As**, the scratch it came from was stored again and again until it was saved once more, and after **Discard** Quit did not end, as in `0.3.2` | It is stored when its text has changed | `a_scratch_with_an_uncertain_save_as_is_stored_once` |

Three more reviewers read these, one after the other, again without a loss of
text or of a tab, and:

| Found | Now | Test |
| --- | --- | --- |
| When closing several tabs stopped at a question or an error, nothing said which tabs another window keeps | The status row names them, and the error, which has an alert, does not take their place | `a_stopped_batch_names_the_tabs_that_another_window_keeps`, `refused_batch_removal_does_not_guard_the_next_tab` |
| A Quit or another close that began before the answer to the last close was stopped when another window keeps that tab, and an open dialog went away | They stay, and the status row names the tabs that are still open, with those of the closes before | `a_batch_names_the_tabs_that_another_window_keeps`, `a_close_that_fails_during_a_move_is_told_once` |
| When the user opened and closed **Help** before the answer to a close from the Tabs pane, the next Cancel opened the pane. After **Close Tab** in the **Actions** menu while no tab was shown it opened the menu | It goes back to where the user was | `a_close_that_is_over_has_no_way_back_to_the_pane`, `a_close_without_a_tab_has_no_way_back_to_the_menu` |
| Of several tabs that had no room in a window, only the last was tried again | The window tries again as soon as it has room for the smallest of them | `the_smallest_missing_tab_comes_first` |
| An overflow scratch was discarded, and the disk refused the list that follows. Only that was said, and as the message of the shown tab | The alert says first that the scratch is discarded | `a_discard_is_told_when_the_list_after_it_fails` |
| An edit of a scratch was made, but where its caret goes could not be read. The scratch was stored again and again until it was, and Quit did not end, as in `0.3.2` | It is stored once, and Quit ends. In the next window the caret is where it was before the edit | `an_edit_without_its_caret_is_stored` |
| A terminal test failed on macOS now and then. A frame comes in pieces there, and the test took a part of it for the whole: its next key followed an Escape within 40 ms, which makes it that key with Alt | The tests keep a key apart from an Escape, and read the screen only when a frame is whole. They also pass when the screen arrives in random pieces | `move_tabs_private_comparison_rejected` |

Random keys and clicks ran on the result of all this once more and found the first
of these. A short review of its fix found the others:

| Found | Now | Test |
| --- | --- | --- |
| `ede` ended with a stack overflow, as `0.3.2` does there: in a window smaller than 40×8 nothing takes the focus from the button of a dialog that has gone, and Enter on that button called itself without end. On the heading of a tab, which is not drawn there either, Enter switched to that tab | Enter presses nothing that is not drawn | `enter_presses_nothing_that_is_not_drawn` |
| Enter and Space still pressed the folder panel and the list of results of **Find** in such a window, as in `0.3.2`: a file opened, the panel collapsed, a name field began | They press nothing there either | `a_panel_that_is_not_drawn_is_not_pressed`, `result_list_pages_and_jumps_within_its_rows` |
| When closing several tabs had stopped at an error, and the same error came again after other news, it waited behind the next notice | It takes the row as any news does | `what_an_event_told_is_news_after_other_news` |

Two observations are left as they are; `0.3.2` has them too:

- A save that fails while the Tabs pane is open is told in the status row and by
  the marks `*!`, but not by the dialog that it has otherwise.
- When the disk refuses even more often in a row, New Session and Open Folder can
  fail after the session was created, and the same refusal can keep the window
  from taking it back. An empty session then stays in the list.

Each correction in these tables was switched off once, and its test failed.

### Changes after the user's test

The user tried the finished feature on 2026-12-23 and asked for two changes
([decisions 35 and 36](overview.md#decisions)):

| Before | Now | Test |
| --- | --- | --- |
| Expanding a group switched from the tab on the screen to the group's first tab | The tab stays, with its caret and **Find**'s current match, and typing goes on in it at once. The group opens beside its chip, which stays where it was clicked. The strip moves only when the chip and its first tab would not both be in view. With no tab on the screen, the group's first tab is shown as before | `expanding_keeps_the_shown_tab`, `expanding_shows_a_tab_when_none_is_shown`, `a_match_stays_while_its_tab_is_shown`, `typing_is_ignored_only_during_a_toggle_that_switches`, `a_group_expands_beside_its_chip`, `an_expanded_group_comes_into_view`, `a_chip_stays_in_view_beside_a_pinned_tab`, `a_group_that_fits_holds_nothing` |
| The Tabs pane took the window's full height, however short its list was | It is as high as its list needs, from 20 rows up to the window's height less 2. Highlighting and checking rows does not change its size, so a double-click hits the same row twice | `the_frame_follows_the_list`, `choosing_keeps_the_size` |

## Decisions

- **A running older window cannot save at all** (A16; amends decision 21).
  Decision 21 says that such a window "stops saving session changes". The
  live check showed more: every save goes through the session catalog, so
  **Save** and **Save As** to a file fail too, and Quit is refused, until the
  pin, group or 65th tab is gone. Nothing is lost silently: the text stays in
  the window, the profile is unharmed, and the window saves again as soon as
  the new version has undone the change. `0.3.2` is released and cannot be
  changed, so the README now says this in full and tells the user to quit
  older windows first.
- **Close Tabs to the Left and Right need no session.** Stage 03 had them say
  `Pins and groups need a session.`, but they place nothing, and the context menu
  offers them there. They now close tabs in such a window too.
- **An unconfirmed change is not repeated.** Stage 02 has an uncertain
  publication resolved by its receipt before the window is answered. When the
  disk refuses that as well, the answer names both facts: the change is made,
  and it is not confirmed yet. This holds for every change of the catalog, not
  only for pins and groups.

## Validation record

Status: implemented on `stage/tab_grouping_acceptance` at `0.4.0-dev.8`
(`ede --version` reports `ede 0.4.0-dev.8`), with corrections at `0.4.0-dev.10`,
which have [a record of their own](#record-of-the-corrections) below. The user
approved `0.4.0` on 2026-12-23. `Cargo.toml` and the `ede` entry in `Cargo.lock`
were then finalized, with no other change to the code. The two changes that the
user asked for on the same day came after that and have
[a record](#record-of-the-changes-after-the-users-test) as well.

The *final build* is the release build of the last change to the code
(`d49e52d` in pull request 68), with all corrections made until then. What ran on
an older one says so. Each scenario is a script that starts `ede` in the terminal, sends
the input, reads the screen and checks it; the implementer ran them and looked
at the pictures. Real keys and mouse buttons were pressed through the window
system (`xdotool` on X11, Quartz events on macOS). To read the screen, a small
relay sat between the terminal and `ede`, passing every byte on unchanged in both
directions. The user's own Mac and Ubuntu desktop were not used: the terminals
ran in a container and on GitHub's macOS runners.

| Environment | Input | Scenarios |
| --- | --- | --- |
| tmux 3.4, Ubuntu 24.04 container, 120×30 unless noted | keys and SGR mouse reports sent to the pane | A1 to A16 |
| Ptyxis 49.1 (VTE 0.80.3) of Ubuntu 25.10, on a virtual X11 display | real keyboard and mouse | A1 to A16; its window does not go below 44×15, so A2 stops at 44 columns and 40×8 is not possible |
| GNOME Terminal 3.52 (light), xfce4-terminal (dark), xterm 390 (light), kitty 0.32.2 (dark) | real keyboard and mouse | A6 at 120×30 and 40×8, A8, A15; a chip and the wheel |
| Terminal.app on macOS 26.7 and 15.8 (GitHub runners), dark on 26.7 with A3, A4, A15 also light, light on 15.8 | real keyboard and mouse | A1 to A13, A15, A16 |
| iTerm2 3.7.10 on macOS 26.7 (GitHub runner), dark; A3, A4, A15 also light | real keyboard and mouse | A1 to A13, A15, A16 |
| iTerm2 3.7.10 on macOS 15.8 (GitHub runner), dark | real keyboard and mouse | A1 to A9, A11 to A13, A15 |

The runs on macOS are from builds before the last corrections, since GitHub often
had no machine for them. iTerm2 on 26.7 and Terminal.app on 15.8 lack the last two:
the divider under **Close** and the text of the highlighted row. Terminal.app on
26.7 also lacks the one that keeps the second click on a row off the buttons for
that row, and iTerm2 on 15.8 everything under [Quick clicks](#quick-clicks) and
[The second click of a double-click](#the-second-click-of-a-double-click).

| Check | Result |
| --- | --- |
| A1 | Pass. 150 files; the wheel (143 steps) and the arrows (142 clicks) go through three-digit counts, and hidden and shown tabs add up to 150 at every step. Edits at both ends are saved. The 151st tab is refused with `Storage resource limit: 150 open tabs`. Three full sessions in one window, 0.6 to 1.6 s to the first text of the second and third. |
| A2 | Pass. Pinned from the Actions menu, a context menu and the pane. With 15 pinned tabs the area takes 43 of 87 cells and ends in `▪+9`; a click there opens the pane. From 120 to 40 columns and back the strip is the same as before; at 45 columns the area is the single slot `▪15`. |
| A3 | Pass. `Name the group.`, `Pinned is reserved.`, `A group named Docs already exists.` and `Use at most 24 cells.` The previewed color is the one the group gets. Eight groups have eight colors, the ninth repeats one. All eight are readable under bold black text on dark and light (contrast 5.7 to 12.2); no shade changes. |
| A4 | Pass, including the empty screen without an error and all three ways back. |
| A5 | Pass for all five routes; Find Next goes through three collapsed groups in display order. |
| A6 | Pass at 120×30, 120×24 and 40×8. |
| A7 | Pass. A mixed selection is refused with `Unpin or ungroup 2 tabs to move`. |
| A8 | Pass. Shift+F10 opens the menu in tmux, xterm, kitty, iTerm2 and, since the correction above, Terminal.app. iTerm2 needs **Right click reported to apps** for the right-click, as the README says. GNOME Terminal, Ptyxis and xfce4-terminal keep that key for themselves, as the live acceptance of feature 003 found in Ptyxis; there the menu opens by right-click or with another key bound to `tab_context_menu`, which was checked in Ptyxis. |
| A9 | Pass. A full destination is refused with `Destination exceeds 150 open tabs`; a name collision reports `Moved group Docs to default as Docs (2)`; unsaved text and undo history move along. |
| A10 | Pass. The other window shows a change after at most 0.27 s and keeps its caret, unsaved text and collapsed groups; typing during six pin changes loses nothing. The next window starts with the groups collapsed as in the window that last changed them, as stage 02 specifies. |
| A11 | Pass. Everything but Stdin returns, the remote tab from its cached copy. Scratches are numbered per window, as before. On macOS the piped input had ended before Quit; its tab was a scratch by then and came back, pinned, as the README describes. |
| A12 | Pass. `0.3.2` answers `Recovery profile at … is unusable: Unknown session record kind`, or `… Session has too many ordinary tabs` with 65 tabs, exits with status 1 and leaves every file byte-identical, for a pin, a group and a 65th tab alike. It opens the profile again once the pin is gone. A profile without pins and groups goes back and forth: `0.3.2` opens what `0.4.0` wrote, `0.4.0` opens it again, and `0.4.0` opens one that `0.3.2` wrote last, with its folder session, and pins in it. |
| A13 | Pass with mouse capture off: clicks do nothing, and every action was reached from the Actions menu, bindings and the pane. |
| A14 | Pass at 80 columns. |
| A15 | Pass. `▪ ║ ▸ ▾ ━` take one cell and `├─ └─` two in every terminal, and the rows line up. |
| A16 | **Not as expected** in one point, the same for the pin, the group and the 65th tab. The old window reports `Session refresh failed: Unknown session record kind` (`Session has too many ordinary tabs`), keeps its text in memory and damages nothing. It cannot save that text to a file, though: `Save failed: … Use Save As (F4).`, and Save As fails as well. Quit is refused. Once the pin, group or tab is gone it saves and checkpoints again. See [Decisions](#decisions). With a `config.toml` that binds the new commands, `0.3.2` shows `Settings error` and uses its defaults for the whole file; it still edits and saves. |

A 180 MiB file and files with Japanese and Korean names were pinned, grouped,
edited and saved without a stall or a misplaced cell.

Performance, `full_session_benchmark` in a release build, median and 95th
percentile in milliseconds:

| Action | CI Linux runner, 150 tabs | same, 64 tabs | same, `0.3.2`, 64 tabs | CI macOS runner, 150 tabs | same, 64 tabs | same, `0.3.2`, 64 tabs |
| --- | --- | --- | --- | --- | --- | --- |
| Switch to the next tab | 16.1 / 16.2 | 16.1 / 16.2 | 16.0 / 16.1 | 22.6 / 53.6 | 30.7 / 80.7 | 29.3 / 72.5 |
| Type a character | 16.1 / 16.2 | 16.0 / 16.1 | 16.0 / 16.1 | 53.8 / 69.5 | 54.8 / 69.6 | 53.9 / 67.4 |
| Scroll the strip | 17.0 / 18.1 | 17.0 / 17.0 | 17.0 / 17.0 | 68.7 / 156.0 | 80.6 / 156.1 | 96.7 / 156.0 |
| Open the Tabs pane | 17.2 / 17.5 | 17.2 / 17.9 | 17.2 / 17.2 | 42.4 / 81.2 | 44.2 / 77.2 | 37.3 / 60.2 |
| Turn Multi Select on or off | 17.2 / 17.3 | | | 95.3 / 159.2 | | |
| Select or clear all 150 tabs | 17.2 / 17.3 | | | 87.3 / 155.8 | | |
| Pin or unpin the active tab | 17.3 / 17.3 | | | 30.2 / 60.6 | | |
| … until the other window shows it | 166.9 / 265.5 | | | 248.7 / 426.1 | | |
| Ungroup a group of ten | 17.2 / 17.3 | | | 29.4 / 39.1 | | |
| Pin or unpin all 150 tabs | 17.3 / 17.4 | | | 30.3 / 61.8 | | |
| … until the other window shows it | 179.6 / 262.4 | | | 213.6 / 387.6 | | |

- Each action has 40 samples; ungrouping and pinning all tabs have 10, so there
  the 95th percentile is the slowest one.
- On Linux every action is on the screen after about one frame (16.7 ms), full
  session or not, as in `0.3.2`. A frame hides differences below its length; the
  processor times below show those.
- On the Linux runner the other window shows a change after 24 ms at the earliest
  and 274 ms at the latest: up to 250 ms until it looks at the catalog, and less
  than 25 ms for the change and its display. On the macOS runner the same took
  less than 180 ms beyond the wait in 95 of 100 cases. Both are within the one
  interval that is required.
- The macOS runner is a virtual machine whose timers fire late, for `0.3.2` as
  well. Six runs of each version in turn on another such runner, 64 tabs, gave
  the same ranges for switching, typing and scrolling. Opening the Tabs pane
  took 41 to 47 ms against 34 to 37 ms in `0.3.2` (medians), which was
  investigated. macOS hands a program's output over in pieces of 1 KiB, and the
  benchmark sleeps for a millisecond between two looks, which lasts 5 to 10 ms on
  that runner. With 64 tabs the pane now fills the window, so its frame is about a
  tenth longer and can need one look more. A reader that waits for the output, as a
  terminal does, had the whole frame after 23 to 28 ms from either version (three
  runs of 60 each), and both used 14 ms of processor time to open and close the
  pane.
- Processor time, from the kernel's scheduler statistics in the Linux container,
  at 64 tabs without pins or groups, this stage against `0.3.2`, two runs where two
  numbers are given: opening and closing the Tabs pane 2.3 and 1.8 ms against 1.9
  and 1.9 ms; a wheel notch over the strip 0.6 and 0.5 ms against 0.2 and 0.4 ms,
  a small part of a frame, with as much between two runs as between the versions;
  a tab switch with its frame 0.87 ms against 0.92 ms; an idle window 15 ms a
  second against 16 ms.
- With 150 tabs a tab switch takes 1.2 ms, with pins and groups 1.3 ms, and an
  idle window 27 and 29 ms a second (2.9% of one core).
- Resident memory with 64 tabs is 11.7 MiB against 11.1 MiB, with 150 tabs
  14.0 MiB.
- All of these numbers are from the build before the corrections under
  [Quick clicks](#quick-clicks) and
  [The second click of a double-click](#the-second-click-of-a-double-click). The
  final build was compared with it in the Linux container, two runs of each in
  turn: the medians of the full session are 16.3 to 20.5 ms against 16.3 to
  20.6 ms, and until the other window shows a change 158 to 178 ms against 156 to
  178 ms. In one run the older build scrolled the strip in 1.5 ms, without having
  to wait for the next frame.

Regression, Linux container (Ubuntu 24.04, Rust 1.100.0): `cargo fmt --check`,
`cargo clippy --locked --all-targets -- -D warnings` and `cargo test --workspace
--locked` with `ulimit -Sn 256` pass (1,577 tests). The results of CI, on Linux
and macOS, are on pull request 68. The benchmarks under a memory cap run there
with the limits that they had. One script changed: that of
`large_highlighting_and_search_overlap` clicked **Options** in Find and at once
the scope **[Current tab]**, which comes up in its place. Since that is a
double-click now, it clicks the other end of the scope.

### Record of the corrections

What changed in `0.4.0-dev.10`, listed under
[Corrections after the second review of the whole feature](#corrections-after-the-second-review-of-the-whole-feature),
was checked in the same way: on Linux with the release build of the last change to
the code (`ea227d3` in pull request 70), on macOS with that of `7e06cbc`, which lacks
only the last three rows of the tables there. Every scenario gave the result it has
above.

| Environment | Scenarios |
| --- | --- |
| tmux 3.4, Ubuntu 24.04 container | A1 to A14 and A16, A6 also at 24 rows and at 40×8; N7 of stage 09; closing several tabs of which another window keeps two; the 180 MiB file |
| Ptyxis 49.1, dark | A2, A3, A5 to A8, A13, A15; the same closing of several tabs; quick clicks |
| GNOME Terminal 3.52, xfce4-terminal, xterm 390, kitty 0.32.2 | A6, A8, A15; the same closing of several tabs |
| Terminal.app on macOS 26.7.3 and 15.8.3, iTerm2 on macOS 26.7.3 (GitHub runners), dark | A2 to A9, A13, A15; N7 of stage 09; the same closing of several tabs |

- `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings` and all
  1,638 tests with `ulimit -Sn 256` pass in the Linux container. The results of CI,
  on Linux and macOS and with the benchmarks under a memory cap, are on pull
  request 70.
- The terminal tests pass as well when the screen arrives in random pieces of at most
  1,024 bytes, and of at most 150, with pauses of up to 3 ms between them.
- 600 random sequences with two and three windows, on a disk that fails now and then,
  and 630,000 random keys and clicks in one window end without a failure.
- The real program took 85,000 random keys, clicks, pastes and window sizes, two windows
  on one profile and 847 starts. It never crashed, every window took input to the end,
  and every Quit ended.

### Record of the changes after the user's test

The [two changes](#changes-after-the-users-test) were checked with the release build of
`d25e6a1` in pull request 70, on Linux. `c00915b`, which is later, only keeps a chip in
view when a pinned tab comes up; A2 to A8, A10, A11 and A13 ran in tmux with that as well.

| Environment | Scenarios |
| --- | --- |
| tmux 3.4, Ubuntu 24.04 container | all that are named [above](#record-of-the-corrections). A4 now expands a group from its chip and from its menu while an ungrouped tab is active, one of nine tabs that does not fit while the user types on, and one from the empty screen. A6 now has the pane at 20 rows with 5 tabs and at 34 with 24 tabs and two headings, or at the window's height less 2, in windows of 8 to 60 rows and 44 to 120 columns, and at the same size while rows are highlighted and checked |
| Ptyxis 49.1, dark | A2, A3, A5 to A8, A13, A15; closing several tabs of which another window keeps two; quick clicks |
| GNOME Terminal 3.52, xfce4-terminal, xterm 390, kitty 0.32.2 | A6, A8, A15; the same closing of several tabs |

- Every scenario gave the result it has above. None was repeated on macOS, where CI
  runs the terminal tests.
- `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings` and all
  1,647 tests with `ulimit -Sn 256` pass in the Linux container.
- The independent reviewer found no defect. It used chips 62,398 times in 20,000 random
  strips, and checked the pane in 1,088,754 combinations of tabs and window sizes.
  `c00915b` answers its remarks.
- 273 random sequences in one window, with 54,843 keys, clicks and sizes, and 60 with two
  and three windows on a disk that fails now and then, end without a failure. They now
  also check that an expanded group leaves the active tab, that a used chip stays in view,
  and that only the tabs and the window change the height of the pane.

### Requirement trace

Every requirement, interaction rule and decision of the overview, matched to
what shows it. `02 C3` is check C3 of stage 02, whose validation record names
the tests; `A3` is a live scenario above. Every numbered check of stages 01 to
07 has its tests in its own record.

| Requirement | Shown by |
| --- | --- |
| 1 Pinned tabs | 02 C3, C12, C14; 04 C2, C3; 05 C7, C13; A2 |
| 2 Tab groups | 03 C2, C5, C7; 04 C4, C7, C8; 02 C6; A3, A4 |
| 3 One placement | 02 C7; 03 C1, C9; 05 C5, C10; 07 C1; A6, A7, A8 |
| 4 Per session, shared, persistent | 02 C9, C11, C14; 04 C12, C15; A10, A11 |
| 5 Moving between sessions | 02 C8; 05 C10; 06 C1 to C10; A9 |
| 6 Tabs pane | 05 C1 to C18; A6, A7 |
| 7 Context menu | 07 C1 to C11; 03 C2 to C8; A8 |
| 8 Hidden, not dimmed | 05 C5, C10; 07 C1; A6, A7, A8 |
| 9 Tab limit, none on groups | 01 C1 to C12; `a_full_session_with_pins_and_groups_is_accepted`; a group for every tab: `a_full_session_can_have_a_group_for_every_tab`, `a_group_for_every_tab_follows_the_rules`, `a_group_for_every_tab_is_listed`; A1; the full-session benchmark |

| Interaction rule | Shown by |
| --- | --- |
| Display order in strip, pane, F7 and F8, Close Tabs to the Left and Right | 02 C3; 04 C1, C9; 05 C2; 03 C10; A4, A6, A8 |
| Search across tabs follows the display order | `a_search_follows_the_display_order`, `a_new_order_invalidates_a_search`; A5 (Find Next through three groups) |
| Pin and Add to Group put tabs last in the section; Unpin and Ungroup put them first among the ungrouped; several keep their order | 02 C3; 05 C11; A2, A3, A7 |
| New, moved and restored tabs arrive ungrouped at the end | `new_tabs_arrive_ungrouped_at_the_end`, `moved_tabs_arrive_ungrouped_at_the_end`; 02 C8 (`a_restored_scratch_arrives_last`); A4, A9 |
| A group ends with its last tab | 02 C4; A6, A7, A8 |
| Group names: trimmed, 1 to 24 cells, 96 bytes, no control characters, unique without case, `Pinned` reserved | 02 C2, C5; 03 C6; A3 |
| Colors: random among the free ones, then among the least used | 02 C6; 03 C7; A3 (eight groups, eight colors, the ninth repeats one) |
| Stdin, follower and remote tabs can be pinned or grouped; the first two are not restored; a group with a live stream does not move | `streams_are_pinned_and_grouped`, `a_pinned_remote_tab_comes_back_pinned`; 02 C4 (`reaping_a_dead_stream_deletes_its_group`); 06 C5 (`a_live_stream_keeps_its_group`); A11 |
| A tab without a shared row is not placed and is shown with the ungrouped tabs | 02 C9 (`tabs_without_a_row_keep_their_neighbour`), C12; 05 C5; 07 C1 |
| No session, no pins or groups | 02 C12 (`only_tabs_of_an_attached_session_are_placed`); 03 C1; 05 C5 |
| Collapsing hides the headings in this window only; the chip counts the tabs | 04 C4, C7, C12; A4, A10 |
| Collapsing the active tab's group shows the next visible tab, else the nearest before, else the empty screen without an error | 04 C7, C10, C11; A4 |
| Expanding a group keeps the active tab, and shows the group's first one only while none is shown | 04 C8; A4 |
| A request for one tab expands its group | 04 C9, explicit rows; 05 C4; A5, A14 |
| Previous and Next walk the visible tabs and wrap | 04 C9 (`previous_and_next_skip_collapsed_groups`); A4 |
| A replacement tab is chosen among the visible ones, and no group is expanded for it | 04 C9, other rows, C10; 06 C7 |
| Pinned area: `▪`, markers, at most 12 cells, no `×`; never scrolls; at most half the strip; `▪+N`; the active one always shown | 04 C2, C3, C13; A2 |
| A pinned tab is still closed by Ctrl+W, its menu and the Tabs pane | `close_tab_closes_a_pinned_tab`; 07 C1; 05 C5 |
| Scrolling area, `‹N` and `N›` with three digits | 04 C1, C5; 01 C6; A1 |
| Chip: both forms, bold black on the color, click toggles | 04 C4, C13; A3, A4 |
| Group rule `━` in the group's color | 04 C6; pictures of A3 and A15 |
| Active heading in bold reverse video, pinned or not | 04 C2 (`the_active_pin_is_reversed`); A2 |
| Empty screen when every tab is in a collapsed group | 04 C11; A4 |
| Colors readable under bold black text | A3, dark and light |
| Pane: one highlighted target named in the border, `· active`, no `>`; the button row of each kind of row | 05 C1 to C5, C13; A6 |
| Pane with Multi Select on | 05 C8 to C12; A7 |
| Context menus: the items of each target; what applies only | 07 C1; A8 |
| Close Tabs to the Left and Right stay in the section and run the close checks | 03 C10, C11; 07 C7, C8; A8 |
| Chooser and rename dialog | 03 C2 to C4; 05 C14; A3, A6 |
| Commands: listed under **Menu → Tabs**, bindable, no default key but Shift+F10 in the pane; they say why they do not apply | 02 C12; 03 C1; 04 C14; 07 C4, C5; `documented_default_catalog_matches_dispatch`; A13 |

| Decision | Shown by |
| --- | --- |
| 1, 21 Older versions | 02 C1; A12, A16 and the amendment on running windows |
| 2 Pinned is built in; 15 the name is reserved | 02 C5; 05 C7; A3 |
| 3 Order | 02 C3 |
| 4 Shared placement, own collapsed state | 02 C9, C11; 04 C12; A10 |
| 5 Random colors | 02 C6 |
| 6 Empty screen | 04 C10, C11; A4 |
| 7 Hidden actions; the mixed move is refused with a count | 05 C10; A7 |
| 8 Moves; Move All | 02 C8; 06 C1, C9; A9 |
| 9 150 tabs | 01 C1 to C5; A1 |
| 10 No Switch button; no collapse control in the pane | 05 C4, C5; A6 |
| 11 Height and width of the pane | 05 C1 (`the_frame_follows_the_list`); A6 |
| 12 Squash merges | Pull requests 60 to 67 and this stage's |
| 13 `collapse_tab_group` | 04 C14; A13 |
| 14 Name and color of a moved group; all or nothing | 06 C2 to C5; A9 |
| 16 Menu with Multi Select on | 07 C4; A7 |
| 17 Boxes stay after a change of placement | 05 C11; A7 |
| 18 No further question before closing a section | 05 C7; 07 C8; A6, A8 |
| 19 Arrow counts include hidden collapsed groups | 04 C5; A4 |
| 20 `!` and `*` on a collapsed chip | 04 C4 (`chips_show_name_count_marks_and_color`) |
| 22 Actions menu lists every command | 03 C1; A13 |
| 23, 31 Comparison tabs | 02 C12; 03 C1, C10; 05 C5 |
| 24 `▪N` alone, chip names down to 8 cells, repeated colors | 04 C1, C2, C4; 02 C6; A2 at 45 columns |
| 25 Next visible tab | 04 C7; A4 |
| 26 What returns to the pane | 05 C6, C7, C12; 07 C8; A6, A7 |
| 27 Tab count in the pane | 05 C1 (`the_tab_count_needs_room`); A6 |
| 28 A restored scratch comes last | 02 C8 (`a_restored_scratch_arrives_last`) |
| 29 Attaching expands the focus tab's group | 04 C9 (`attaching_shows_the_focus_tab_or_the_first_visible_one`) |
| 30 A moved group comes last, expanded | 06 C2, C8; A9 |
| 32 Order of Move All; the replacement focus tab | 02 C8 (`move_all_drops_placement_and_keeps_the_display_order`, `focus_falls_back_to_the_first_tab_shown`); A9 |
| 33 Close to the side stays in the section | 03 C10; 07 C1, C7; A8 |
| 34 Very narrow strips | 04 C1 (`a_narrow_strip_shows_a_chip_and_its_heading_in_turn`) |
| 35 Expanding keeps the active tab | 04 C5, C8; A4 |
| 36 The pane's height follows its list | 05 C1; A6 |
