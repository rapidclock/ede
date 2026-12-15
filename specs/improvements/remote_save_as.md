# Improvement Spec — Remote tabs: Save As a local copy, Open Remote File, tidier controls

**Status** — Implemented, reviewed, CI green on Linux and macOS at `bb965cd`
(`0.2.7-dev.1`); version finalized at `0.2.7` with the user's approval
(2026-12-15). Not merged; the user merges.
**Release** — Target `0.2.7`, a patch from `0.2.6` on `main` (given by the
user). Development builds used `0.2.7-dev.1`; finalized at `0.2.7`.
**Branch** — `enhance/remote_save_as`, based on `main` at `7aaeda0` (0.2.6).

## Current behavior (0.2.6)

1. **Poll status shown twice.** A remote tab shows `[Refresh] [Poll: …]` on
   the rule under the tab strip from 40 columns, and a clickable `Poll: …`
   segment at the right of the status bar from 64 columns. Because the status
   segment needs more width than the top buttons, it never appears without
   them. Stdin and Follow tabs have the same pair for `Follow: …`.
2. **Blank gap between the top buttons.** The stretch from just left of
   `[Refresh]` to the right edge is cleared, so the rule stops and the buttons
   sit on blank cells: `─ [Refresh]      [Poll: On]`.
3. **Save As on a remote tab does nothing useful.** Menu › File › Save As
   (F4) on a read-only tab closes the menu and puts `Document is read-only`
   in the status message. No file browser opens, and the tab stays remote.
4. **Open URL….** The command is called **Open URL…** (menu, shortcuts list,
   command id `open_url`). Its dialog is titled ` Open URL ` with one line of
   text, `Read-only http:// or https:// URL:`, above the field.
5. **Remote tab names.** The label is the last non-empty segment of the URL
   path as entered (query and `#fragment` ignored), or the host when the path
   is `/`. It is not percent-decoded and does not follow redirects; control
   characters are escaped. The tab strip and Tabs pane mark it with `@`.
   Tabs with the same label are not told apart.

## Requested outcome

### 1. No stream toggles in the status bar

The status bar no longer shows the `Poll: …` segment of remote tabs or the
`Follow: …` segment of Stdin and Follow tabs. The top-right buttons, Tab
Details, and the Streams menu keep their controls. The 16 cells the segment
reserved go back to the status text and document fields.

### 2. Rule between the buttons

The rule under the tab strip continues between `[Refresh]` and `[Poll: …]`
and between any button and the right edge, so each button reads as its own
box on the line: `──[Refresh]──────[Poll: On]`. Buttons keep their fixed
slots; a label change (`Off` → `Waiting`) still never moves its neighbour.

### 3. Save or Save As a local copy

**Save** (Ctrl+S) and **Save As** (F4), from the keyboard or Menu › File,
behave the same on a remote tab: they open the file browser in Save mode in
the launch directory. The field holds only that directory (`/launch/dir/`),
as for any Save As; ede never fills in the URL's file name, which can be a
long hash.

- Saving writes the retained bytes exactly as downloaded to a **new** path,
  like every Save As in ede: an existing name is refused with
  `Destination exists. Enter a new name`.
- As with Save As, the destination is checked and reserved **before**
  anything is written: a path open in another tab or held by another save is
  refused (`Save As destination is busy in another tab or save`), the window
  will not open it while the copy runs, and in a session the catalog
  reserves it against other windows (`Save As refused: …`).
- Poll and Refresh checks of the tab wait while the copy runs, so the file
  holds the text the tab shows.
- A restored tab whose cached copy could not be read has nothing to save:
  `No downloaded text to save; Refresh first`.
- The status then reads `Saved local copy as NAME`; a refused or failed
  write reads `Save did not publish: reason`.
- On success the remote tab is **replaced in place** by an ordinary local
  file tab for that path: same position in the tab strip, editable, labelled
  with the file name, loaded from the new file. Polling and Refresh stop, the
  `@` mark, the remote status text, and the Remote and Certificate rows in Tab
  Details go away, and the tab's remote cache entry is dropped. A saved
  session restores it as the local file.
- Cancel, or a failed save, leaves the remote tab exactly as it was.
- While the download or a Refresh/Poll check is still running, Save and
  Save As are refused with `Wait for the download to finish, then save`.
- An **Incomplete download** can be saved; the browser is titled
  ` Save partial download as (new path) ` so the partial text is not
  mistaken for the whole file.
- If the file is written but the tab cannot be switched to it, the remote
  tab stays and the status says where the copy was saved and why the tab was
  kept.

### 4. Open Remote File

- The command is renamed **Open Remote File…** in the File menu, the
  keyboard shortcuts list, and the README. The settings key `open_url` and
  any user binding to it keep working.
- The dialog is titled ` Open Remote File ` and laid out as:

  ```text
  URL: [ https://example.com/data.json          ]
  Must be http:// or https://.
  Opens read-only.
  ```

  A validation error replaces the notes' area in red, as today.

The field label is `URL:` for now (decision below).

### 5. Tab names

Unchanged, and recorded here as the answer to the user's question (see
Current behavior 5). No change proposed unless the user asks for one.

## Scope and constraints

- No change to downloading, polling, TLS, Allowed domains, or the
  remote cache format beyond dropping a replaced tab's entry.
- Save As writes bytes, not re-encoded text; a BOM and line endings are kept.
- Stdin and Follow tabs keep their current Save and Save As behavior.

## Approved decisions (2026-12-15)

1. The status-bar `Follow: …` segment goes too, to save screen space.
2. An Incomplete download may be saved, titled `Save partial download as`.
3. The dialog field is labelled `URL:` for now. The user may add other
   protocols later and then rename it `URI:`.
4. Save behaves like Save As on a remote tab.
5. The file name field starts empty.

## Acceptance criteria

1. A remote tab at 64+ columns shows no `Poll:` text, and a Stdin tab no
   `Follow:` text, in the status bar; the top buttons still work.
2. The upper rule draws `─` between `[Refresh]` and `[Poll: …]` and right of
   `[Poll: …]`; slot positions are unchanged for every Poll label.
3. Save and Save As on a downloaded remote tab open the file browser with an
   empty name; saving replaces the tab, in the same position, with an
   editable local tab whose file bytes equal the download; polling stops; the
   session row becomes the local file.
4. Cancel or a failed write leaves the remote tab unchanged.
5. Save and Save As during `Connecting`, `Downloading`, or a check show the
   wait message and open nothing. An Incomplete download opens the browser
   titled `Save partial download as`.
6. The menu, shortcuts list, and dialog say **Open Remote File**; the dialog
   shows `URL:`, `Must be http:// or https://.` and `Opens read-only.`; a
   binding saved under `open_url` still opens it.

## As built

- **Status bar.** `Control::StatusPoll` and `Control::StatusFollow` and the
  16-cell slot they reserved are gone (`src/ui.rs`). The upper rule is no
  longer cleared under the live-tab buttons; they draw over it.
- **Open Remote File.** `Command::OpenUrl` keeps its id `open_url`; only its
  label changed. The dialog lays out `URL: ` and the field on the first row,
  the two notes on the next two, and the error in red in place of the notes
  (`render_open_url`). It fits 40×8.
- **Save on a remote tab.** The app routes Save and Save As on a remote tab
  to `AppState::save_remote_copy`, which waits (`WAIT_FOR_DOWNLOAD`) unless
  the download has stopped and no check is running, and otherwise opens the
  picker in the new `picker::Mode::SaveRemote`. This also answers the key
  before the first bytes arrive (no document yet). Submitting sends
  `Action::SaveRemoteCopy(tab, path)`.
- The editor (`src/editor/remote_copy.rs`) repeats the wait check, then
  reuses the Export Retained Copy worker (`start_export` with `replace`),
  which publishes only a new path. When it reports the file published (or
  published with uncertain durability, reported as such), it:
  1. converts the catalog row with `TabChange::Convert` to a named row; the
     catalog reclaims the cached body object;
  2. drops the live tab (reader, checks, and any cache write in progress,
     whose staged file deletes itself);
  3. renames the tab and resets its state (`reload_tab_as`), keeping the
     input epoch, so the open queue loads the new file into the same tab id.
  If the tab is gone or no longer remote, or the catalog refuses, the tab is
  kept and the status says `Saved local copy to PATH; kept the remote tab:
  reason`.
- `INCOMPLETE_DOWNLOAD` names the phase the title checks.
- **Review round 1 fixes.** `Coordinator::save_remote_copy` now, before
  starting the worker: refuses a destination that `reserved()` holds or a tab
  has open; takes the path's memory charge; and in a session reserves the
  path in the catalog (`reserve_shared_copy`, the Save As claim). The
  destination, charge, and claim travel in `RemoteCopy` inside the export.
  `reserved()` and the reserved-path list include it, so `add_named` refuses
  it. Settling always releases the claim (also when the worker cannot start,
  `abandon_remote_copy`). With the charge held, nothing can fail after the
  catalog conversion. `start_due_check` skips a tab being copied. Refusals and
  outcomes go out as `Event::Exported`, which the app shows. `reload_tab_as`
  advances the input epoch, as a shared reload does.
- **Esc during the reload** (review finding 4, accepted as is): right after
  conversion the tab is loading its file like any opened path, and Esc
  cancels that open and closes the tab, as for any open. The file is already
  on disk and can be reopened.
- A launch with file or URL arguments does not attach the default session,
  so the restore check opens the URL from the menu (existing behavior, for
  local files too).

## Validation record

Environment: Linux container, Rust stable, `cargo test`, 2026-12-15.

| # | Criterion | Check | Result |
| --- | --- | --- | --- |
| 1 | No stream toggles in the status bar | `ui::tests::live_tab_controls_sit_top_right_and_act_on_the_tab` (no `Poll` on row 23, no `Follow`), `footer_*` widths test (`follow` state: no `Follow`, no hit target) | Pass |
| 2 | Rule between and after the buttons; slots fixed | same live-tab test: `──[Refresh]──────[Poll: On]`, `─[Refresh]─[Poll: Waiting]`, `──[Follow: On]`, Refresh area unchanged | Pass |
| 3 | Save/Save As replace the tab with the local copy | `editor::remote_copy::tests::saving_a_remote_tab_replaces_it_with_the_local_copy` (bytes with CRLF, same index and id, label, editable, row `Named`, cache object reclaimed, no object left from an in-flight cache write, restored after restart); `tests/terminal.rs::saving_a_remote_tab_switches_it_to_the_local_copy` (Open Remote File, Ctrl+S, type, save, restart) | Pass |
| 4 | Refused or failed write keeps the remote tab | same editor test (existing file refused, `Save did not publish`, tab still live); `a_copy_for_a_tab_that_is_not_remote_keeps_the_tab`; `a_peer_reservation_refuses_the_copy_before_writing` (nothing written, tab still remote) | Pass |
| 4a | Destination reserved like Save As; checks wait | `a_remote_copy_reserves_its_destination_and_holds_checks` (no session: open tab refused, destination unopenable and listed reserved during the copy, Refresh held, second copy refused, one tab on the file, reservation released); shared test reserves again after settling (claim released) | Pass |
| 4b | Nothing to save | `a_remote_tab_without_text_cannot_be_saved`; app test (stopped tab without a document) | Pass |
| 5 | Wait while connecting, downloading, or checking; partial title | `app::tests::saving_a_remote_tab_asks_for_a_new_local_path` (Save and Save As; no document; downloading; checking; empty name; launch dir; `SaveRemoteCopy`; Stdin stays read-only); editor test (check running); `ui::tests::saving_a_remote_tab_titles_partial_downloads` | Pass |
| 6 | Open Remote File label, layout, error | `ui::tests::open_remote_file_dialog_shows_url_row_and_notes` (80×24 and 40×8); terminal test sees the title and note | Pass |

Mutation checks (single deliberate edit, reverted), review round 1: removing
the check hold in `start_due_check`, the open-tab check, the export
destination in `reserved()`, the catalog release on settle, or the
second-copy refusal each fails `remote_copy` tests. Earlier: removing the check-running
condition in `AppState::save_remote_copy` fails the app test; removing it in
`Coordinator::save_remote_copy` fails the editor test; restoring the old
`ready()` guard fails the app test's connecting case. Before the app routing
existed, the app and UI tests did not compile (`Mode::SaveRemote` missing);
the dialog test failed on the old ` Open URL ` title.

`cargo fmt`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`
(all targets) pass.

Independent review, round 1 (fresh agent, `REVIEW.md`): findings 1
(destination not reserved), 2 (failure after catalog conversion), 3 (checks
during the copy), 5 (nothing to save), 6 (refusal not shown), and 7 (input
epoch) fixed as above; 4 accepted and documented.

Re-review at `e7354d5` (same agent): all findings resolved or accepted. The
reviewer reproduced the mutation results. Experiments confirmed the
following:
- Close and Quit during a copy cancel it, release the claim before
  replaying, and prompt as usual.
- Close Session and Move Tabs are refused while the claim is held.
- The window's own claim does not block its own conversion.

Two notes are left as is:
- A failed claim release says "release pending" and is not retried, the
  same as Save As.
- A memory-budget failure taking the path charge is reported as an action
  failure rather than through the save status.

CI on `8d678b6`: the Linux job failed once in
`enhanced_cmd_delivery_and_restoration`. The cause is a fixed 500 ms startup
window for the terminal's keyboard reply (`src/runtime.rs`), which this
change does not touch. The test passed 15/15 locally, and this was its only
failure in the last 40 failed runs. The job was re-run once.

CI on `e7354d5`: the macOS job failed in
`editor::polling::tests::due_check_waits_for_a_free_live_slot` (slots 2, not
3). The cause is a test race:
- A reader's thread shows the end of its download or check, and only then
  exits and frees its live slot.
- The test overwrote the slot count before the download's slot was freed,
  and asserted the count before the check's slot was freed.
- `remote_tab_downloads_read_only_and_exports` asserted zero slots with the
  same race.

Reproduced by delaying the slot release by 30 ms (temporary edit in
`stream.rs`): both tests then fail. The fix makes the tests wait for each
release, under the usual test deadline. With the delay, all library tests
pass; without it, the full suite passes.
