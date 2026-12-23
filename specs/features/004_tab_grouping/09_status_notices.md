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
2. **Deliberate input ends it**: a key press or repeat, typed text, a command,
   a paste, a mouse button going down, or the wheel. What only completes or
   accompanies an earlier input does not: a key or button release, a drag,
   pointer movement, a change of focus, a resize.
3. **News from the editor replaces it at once.** News is a message of the
   active tab that differs from the one published before, unless it is
   routine. These are routine, because they change by themselves and ask
   nothing of the user:
   - everything while the tab loads, and `Ready`;
   - the state of a live tab: `Following | … bytes`, `Remote | Checked …`, but
     not the first report that the source or a check failed;
   - progress in bytes of a refresh from disk, and `Saving`;
   - `Scratch checkpoint retained`;
   - what the row says while no tab is shown: `No open tabs`,
     `Docs collapsed · 3 tabs`.

   The message of a tab that comes to the front is not news either: it was
   there before.
4. **A newer notice replaces an older one.**
5. **Order in the row.** As before, a paste being received, a wait for a save
   and a clipboard outcome have the row to themselves, and the warning of a
   name edit outside the opened folder stays until the edit ends. A notice
   comes next, then the editor's message.
6. **Severity.** A warning keeps its `Warning:` prefix for as long as it shows.
7. **No exceptions.** Everything the window writes to the row by itself is a
   notice: refusals and results of the folder panel, saves of a tab that is not
   shown, Close Session, tab and group commands, line numbers, Follow, Poll and
   Refresh, paste, mouse capture, exports, field errors, and the `Busy` and
   `Suspension unavailable` warnings. A save of the shown tab is told by that
   tab's own message.

The rule of the issue, that any changed message replaces a notice, would not
have fixed its own example: a followed file reports a new number of bytes with
every update. Hence the routine messages in rule 3.

Consequence: a notice can stay after it stopped being true, for example `Wait
for the delete to finish.`, until the next key.

## Checks

| Check | Behavior |
| --- | --- |
| N1 | A notice stays through screens that repeat the message, and each kind of routine message in rule 3. |
| N2 | Each input of rule 2 ends it and shows the editor's message; each of the others leaves it. |
| N3 | News replaces it; so does a second notice. The other tab's message does not when a tab comes to the front. |
| N4 | Each writer in rule 7 goes through the mechanism; none writes to the row directly. |
| N5 | The outside-folder warning, the paste, wait and clipboard states keep their place. A warning keeps its prefix. |
| N6 | The notices of line numbers and tab commands behave as their own tests require. |
| N7 | In a terminal, the reproduction above shows the notice until the next key while the followed file keeps growing. |
| N8 | `folder_panel_explains_loops_and_broken_links` passes without its retries, 300 times in a row under load. |

## Validation record

Pending.
