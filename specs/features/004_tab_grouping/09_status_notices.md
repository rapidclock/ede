# 09 — Status notices

Stage version `0.4.0-dev.9`. Base `feat/tab-grouping` with stages 01–08
merged. Implementation branch `stage/status_notices`.

This stage fixes a defect that is older than the feature
([issue 56](https://github.com/rapidclock/ede/issues/56), found while
reviewing feature 003). The user asked on 2026-12-23 to include it in `0.4.0`.
It adds no part of tab grouping.

## Defect

The status row has two writers. The editor publishes a message with every
screen. The window writes its own, a *notice*: why an action was refused, or
what became of one. Every published screen rewrote the row with the editor's
message, so a notice could go before it was read, or before it was drawn.

Reproduction, on `0.3.2` and on stage 08:

1. In a folder with a link loop (`ln -s . loop`) and a log that grows
   (`while :; do date >> app.log; sleep 0.1; done`), run `ede .`.
2. **Menu → Streams → Follow File**, `app.log`.
3. Select `loop` in the folder panel and press Enter.

Expected: `loop leads back to a folder above it.` until the next key or click.
Actual: the row goes back to `Following | Waiting for more · 3109 bytes ·
read-only` within a tenth of a second.

Nothing else is affected: the action is refused correctly, and files, text and
recovery data are not touched.

Two kinds of notice were already kept: those of Toggle Line Numbers (`0.3.1`)
and those of the tab commands (stage 03), each with a field and rules of its
own.

## Outcome

Every notice stays until the user has had the chance to read it. There is one
mechanism for all of them.

## Rules

1. **A notice stays** through published screens, until one of rules 2 to 4
   ends it. The row then shows the editor's current message.
2. **Deliberate input ends it**, if the row shows it and not what goes before
   it in rule 5. Deliberate is a key press or repeat, typed text, a command,
   the start of a paste, a mouse button going down, or the wheel. What only
   completes or accompanies an earlier input does not: a key or button release,
   the end of a paste, a drag, pointer movement, a change of focus, a resize.
   Neither does a press that acts on nothing, as the second one of a
   double-click whose first click closed a menu and caused the notice.
3. **News from the editor replaces it at once.** News is a message of the
   active tab that differs from its last news, unless it is routine. These are
   routine, because they change by themselves and ask nothing of the user:
   - everything while the tab loads, and `Ready`;
   - the state of a live tab: `Following | … bytes`, `Remote | Checked …`, but
     not the first report that the source or a check failed, or failed in
     another way;
   - a clean tab that takes the new contents of its file or of another window:
     `Changed on disk; refreshing`, the progress in bytes, `Refreshed from
     disk`, `Disk baseline updated`, `Refreshed from session`. Edits that a
     change on disk leaves behind, and undo history that it costs, are news;
   - `Saving`, `Scratch checkpoint retained` and the progress of a delete;
   - what the row says while no tab is shown: `No open tabs`,
     `Docs collapsed · 3 tabs`.

   Routine messages in between do not make the same news new again, except
   `Ready`, which says that it is over. A warning about the file on disk that
   still holds is repeated after an edit or a copy, but it is no news again
   either. News with the text of the notice leaves the notice, and its
   severity. The message of a tab that comes to the front is no news: it was
   there before. What the editor has to say about the session, and not about the
   tab that shows, it therefore gives the window as a notice: that the session
   was closed or `default` could not be shown; what became of a pin, a group, a
   group move, another session, an overflow scratch or a tab that was to be
   closed, also when it failed; and what the disk has not confirmed, which only
   **Save As** tells with the save.
4. **A newer notice replaces an older one.** Progress does not: that of a
   delete changes its own notice, and once something else has the row, only
   the result takes it back. News that no frame has shown is not lost, whether a
   notice came right after it, a routine message, or it came during a paste or a
   wait for a save: it is shown as soon as the row is free, and then stays as a
   notice does, unless `Ready` or another tab comes first.
5. **Order in the row.** As before, a paste being received and a wait for a
   save have the row to themselves, and the warning of a name edit outside the
   opened folder stays until the edit ends. A notice comes next. Then comes the
   editor's message, with the clipboard outcome or `Input ignored until Ready`
   that belongs to it. What a notice covers is kept, and shows after it.
6. **Severity.** A warning keeps its `Warning:` prefix for as long as it shows.
7. **No exceptions.** Everything the window writes to the row by itself is a
   notice: refusals and results of the folder panel, Close Session, tab and
   group commands, line numbers, Follow, Poll and Refresh, paste, mouse
   capture, exports, field errors, and the `Busy` and `Suspension unavailable`
   warnings. So is the save of a tab that is not shown, or that leaves the
   front: it closes after the save, or a switch to another tab is under way.
   Any other save of the shown tab is told by that tab's own message. One
   function writes the row, from the state that these rules describe.
8. **A save is no change on disk.** A save puts the new file in place and then
   verifies it, which takes seconds for a large file on a slow disk. What the
   disk monitor sees of the file meanwhile is not told: what still differs
   after the save is found by the next look, a second later. A successful save
   also ends what was seen before it, of the same path or, after Save As, of
   the old one, and a refresh that this had started. So `Saved` stays. After an
   uncertain save the file can differ because of that save, so a warning about
   the file waits until something else has replaced the message that the save is
   uncertain. A refresh that is given up takes its progress out of the row.

Rule 8 is a second defect, as old as the first. The search benchmarks of CI met
it on slow machines: the row went from `Saving` to `Changed on disk; local
edits preserved`, `ede` read the whole file again, and the row then stood at
`Refresh preparation 1073741864/1073741864 bytes`. The saved file was right.

The rule of the issue, that any changed message replaces a notice, would not
have fixed its own example: a followed file reports a new number of bytes with
every update. Hence the routine messages in rule 3.

Consequence: a notice can stay after it stopped being true, for example `Busy:
retry closing Find/Replace`, until the next key.

Not part of this stage: a refusal by the editor itself, such as `Document is
read-only` after typing into a followed file, is a message of the tab, and the
tab's next update still replaces it.

## Checks

| Check | Behavior |
| --- | --- |
| N1 | A notice stays through screens that repeat the message, and each kind of routine message in rule 3. |
| N2 | Each input of rule 2 ends it and shows the editor's message; each of the others leaves it. |
| N3 | News replaces it, once; so does a second notice. The other tab's message does not when a tab comes to the front, but a session closed elsewhere does. News that no frame has shown follows the notice. |
| N4 | Each writer in rule 7 goes through the mechanism; none writes to the row directly. |
| N5 | The outside-folder warning, the paste, wait and clipboard states keep their place. A warning keeps its prefix. |
| N6 | The notices of line numbers and tab commands behave as their own tests require. |
| N7 | In a terminal, the reproduction above shows the notice until the next key while the followed file keeps growing. So does a notice over a file that is opened as usual and changes on disk, and over a scratch that another window types into. |
| N8 | `folder_panel_explains_loops_and_broken_links` passes without its retries, 300 times in a row under load. |
| N9 | While a save verifies its file, and after it, the monitor reports no change, reads nothing again and leaves `Saved`. So it does after a Save As during a refresh. A change by another program after the save, or during one that fails, is still found. An uncertain save keeps its message. The progress of a refresh that is given up goes. |

## Validation record

Status: implemented on `stage/status_notices` at `0.4.0-dev.9`.

| Check | Result |
| --- | --- |
| N1 | Pass. `a_notice_stays_while_the_editor_repeats_itself`, `a_notice_outlasts_routine_messages`; the tests of the disk monitor, shared refresh, checkpoints, saves, deletes and the empty window check that each message is routine at its source. |
| N2 | Pass. `only_deliberate_input_ends_a_notice`, `a_covered_notice_is_not_ended`, `a_notice_waits_for_the_end_of_a_paste`, `a_double_click_keeps_the_notice_of_the_first_click`. |
| N3 | Pass. `news_replaces_a_notice`, `news_is_told_once`, `a_disk_change_is_news_only_for_a_tab_with_edits`, `another_notice_replaces_it_and_another_tab_does_not`, `the_editor_can_give_a_notice`, `a_close_reports_what_the_row_says`, `unseen_news_follows_the_notice`, `news_without_a_frame_is_shown_after_all`, `news_that_was_shown_gives_way`, `covered_news_can_be_over`, `only_a_visible_status_row_shows_news`. |
| N4 | Pass. `write_status` is private to the module and the only code that sets the row outside tests. |
| N5 | Pass. `changes_outside_the_folder_name_the_real_path`, `the_outside_warning_ends_with_the_edit`, `a_clipboard_outcome_waits_behind_a_notice`, `news_with_the_same_text_keeps_the_notice`; the warnings of refused and failed deletes, a missing folder, a full queue and suspension are checked with their severity. |
| N6 | Pass. Their tests now read the row, not the fields that this stage removed. |
| N7 | Pass, in tmux 3.4 with the release build: the reason stayed for the 5 seconds watched while the file grew every 0.1 s, and the next key showed the bytes again. Release 0.3.2 loses it after 0.05 s in the same script. The other two cases are `a_notice_outlasts_the_refresh_of_a_changed_file` and `a_notice_outlasts_a_peers_typing_but_not_its_close`, in a pseudoterminal. |
| N8 | Pass, 300 of 300 with six at a time on four cores. |
| N9 | Pass. `a_slow_save_is_no_change_on_disk`, `save_as_forgets_the_change_of_the_old_file`, `save_as_ends_a_refresh_of_the_old_file`, `an_uncertain_save_keeps_its_message`, `progress_ends_with_its_refresh`, which failed before the correction, and `a_change_during_a_failed_save_is_found`. |

The live scenarios of stage 08 give the same results in tmux with this stage.

An independent review read the stage three times. It found that a notice could
hide that another window had closed the session, that refreshes from disk still
counted as news, and that what came during a paste, a wait or a name edit
outside the folder could go unseen. All of it is corrected, with tests. A
review of rule 8 found no way to miss another program's change; the Save As
during a refresh and the uncertain save come from it.

Rules 3 and 4 say since `0.4.0-dev.10` that the results of pins, groups and group
moves are notices, and that a routine message does not hide unseen news. Both come
from a later review of the whole feature, recorded in
[stage 08](08_integrated_live_acceptance.md#corrections-after-the-second-review-of-the-whole-feature).
