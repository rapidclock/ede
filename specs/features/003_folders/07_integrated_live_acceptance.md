# 07 — Integrated live acceptance

Final stage version `0.3.0-stage7`. Base `feat/folders` with stages 01–06
merged. Implementation branch `claude/project-thread-020tyb` (in place of
`stage/folders_live_acceptance`, as for stages 04–06).

## Outcome

The complete feature is verified on one candidate revision in real
terminals with native mouse and keyboard input. Defects and small refinements
found during acceptance are fixed in this stage and recorded below.

## Environments

- macOS host: Terminal.app with mouse reporting on, and iTerm2 if available.
  One dark and one light profile.
- Ubuntu 26.10 in the local UTM guest: Ptyxis, with one dark and one light
  palette. These checks are run by the user's local session or the user;
  record who ran each.
- tmux on either platform for the italic fallback.
- Isolated `EDE_STATE_DIR` and fixture folders created by a script kept in
  the stage notes. Fixtures include nested folders, hidden files, non-UTF-8
  names (Linux), symlinks of each kind from stage 05, a read-only folder and a
  folder with more than 5,000 entries.

## Live scenarios

| Check | Behavior to exercise on both platforms |
| --- | --- |
| A1 | Open Folder from the picker by mouse and keyboard, and `ede DIR`. Open the same folder twice; verify `src (2)`. Usage errors for mixed arguments. |
| A2 | Panel layout at 40×8, 80×24 and full screen. Collapse and expand by button, strip and Ctrl+B. Drag the divider and use Alt+Left/Right. Colors readable in dark and light themes. |
| A3 | Browse by mouse and keyboard, double-click and Enter to open, existing-tab focus, wheel scrolling, Folder Options toggles. |
| A4 | Right-click and Shift+F10 menus, action buttons, New File and New Folder targets, inline name errors, Rename with an open dirty tab in two windows. Case-only rename on APFS. |
| A5 | Delete a file and a folder, cancel each step, the unsaved-edits confirmation, tabs afterwards. |
| A6 | Symlink display and following, loops, outside changes from another terminal, root removal and Retry. |
| A7 | Scratches in a folder session; Save As outside the folder; outside file tabs. Quit and relaunch restores tabs, scratches, panel width, collapsed state, options and expanded folders. |
| A8 | Remove the folder between runs: Sessions mark, disabled Switch, Close with each scratch choice. Restore the folder and verify the mark clears. Close and reopen starts fresh. |
| A9 | Find and Find & Replace with **Current session** in a folder session: matches in unopened files, opening a result, Replace All opening affected files as unsaved tabs, the tab-capacity refusal, skipped files in Summary. **Current session** in an ordinary session behaves as **All open tabs** did. |

## Regression and handoff

- `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`
  and `cargo test --locked` on Linux and macOS. The known flaky
  `clipboard_settings_validate_save_and_reload` guards the fixed Settings
  click race ([#37](https://github.com/rapidclock/ede/issues/37), closed in
  0.2.2); a failure is reported, not skipped.
- Independent review of the integrated feature under `REVIEW.md`.
- Record revision, terminal, inputs, visible results and any blocked case.

## Fixtures

Both platforms use this script. It prints the environment to export, which
isolates the state directory and configuration. Run as an ordinary user: as
root, the read-only folder does not refuse deletes.

```sh
#!/bin/sh
# Folders live-acceptance fixtures. Usage: sh fixtures.sh [ROOT]
# Creates ROOT (default /tmp/ede-accept) with an isolated state dir and
# config home, and prints the env to export. Safe to rerun: it starts fresh.
# ROOT must be absent, empty, or an earlier run's tree (it holds the marker
# file .ede-accept); any other directory is refused, never removed.
set -eu
ROOT=${1:-/tmp/ede-accept}
MARKER="$ROOT/.ede-accept"
if [ -e "$ROOT" ] || [ -L "$ROOT" ]; then
    if [ -f "$MARKER" ] && [ ! -L "$ROOT" ]; then
        # The read-only fixture blocks removal: restore write access first.
        chmod -R u+w "$ROOT"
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
mkdir -p "$ROOT/state" "$ROOT/config" "$ROOT/outside"
chmod 700 "$ROOT/state"
P="$ROOT/proj"
mkdir -p "$P/src/editor/search" "$P/docs" "$P/.hidden_dir" "$P/empty"
printf 'fn main() {\n    println!("needle");\n}\n' > "$P/src/main.rs"
printf 'pub fn find() -> &'"'"'static str { "needle" }\n' > "$P/src/editor/search/mod.rs"
printf '# Notes\n\nneedle in docs\n' > "$P/docs/notes.md"
printf 'readme needle\n' > "$P/readme.md"
printf 'hidden needle\n' > "$P/.env"
printf 'hidden dir needle\n' > "$P/.hidden_dir/secret.txt"
printf 'outside file\n' > "$ROOT/outside/outside.txt"
mkdir -p "$ROOT/outside/dir/sub"; printf 'deep\n' > "$ROOT/outside/dir/sub/deep.txt"
# Symlinks (stage 05): file, folder inside, folder outside, broken, chains, loops.
mkdir -p "$P/links/sib"
printf 'sibling\n' > "$P/links/sib/s.txt"
ln -s ../readme.md "$P/links/file_link"
ln -s ../src "$P/links/dir_inside"
ln -s "$ROOT/outside/dir" "$P/links/dir_outside"
ln -s does_not_exist "$P/links/broken"
ln -s c2 "$P/links/c1"; ln -s c3 "$P/links/c2"; ln -s ../readme.md "$P/links/c3"
ln -s d2 "$P/links/d1"; ln -s d3 "$P/links/d2"; ln -s d4 "$P/links/d3"; ln -s ../readme.md "$P/links/d4"
ln -s . "$P/links/self"; ln -s .. "$P/links/up"; ln -s sib "$P/links/to_sib"
# Read-only folder (delete error case). As root, permission checks do not apply.
mkdir -p "$P/readonly/inner"; printf 'locked\n' > "$P/readonly/inner/a.txt"
chmod 555 "$P/readonly/inner"
# Large folder: 5,200 entries (cap is 5,000) and a few-thousand delete case.
mkdir -p "$P/big"
i=0; while [ $i -lt 5200 ]; do : > "$P/big/f$i.txt"; i=$((i+1)); done
# Case-only rename (APFS) and dirty-rename targets.
printf 'rename me\n' > "$P/docs/readme_case.md"
# Non-UTF-8 name (Linux only; macOS rejects it).
if [ "$(uname)" = Linux ]; then printf 'latin1\n' > "$P/docs/$(printf 'caf\351').txt"; fi
# Second folder with the same base name for the "src (2)" check.
mkdir -p "$ROOT/other/src"; printf 'other src\n' > "$ROOT/other/src/x.txt"
# A folder to remove between runs (A8).
mkdir -p "$ROOT/vanish"; printf 'vanish\n' > "$ROOT/vanish/v.txt"
echo "export EDE_STATE_DIR=$ROOT/state XDG_CONFIG_HOME=$ROOT/config"
echo "# then: ede $P"
```

## Decisions

- **Version.** This stage finalizes as `0.3.0-stage7`. The feature becomes
  `0.3.0` on `feat/folders` in a separate step, after the human approves the
  merge into `main` (overview, AGENTS.md). That step was taken on
  2026-12-18, at the human's request, after the final review below.
- **Rename through another path** (review finding). Rename now moves every
  tab whose path reaches the renamed entry under another spelling, as Delete
  already matched them: a symlinked folder, a `..` component, or `/tmp` and
  `/private/tmp`. Before the rename, the window and the catalog collect each
  spelling in use (`Renamed::prefix`, since dev.18 `Renamed::spelling`, in
  `src/recovery/catalog/registry/retarget.rs`), and `RetargetPaths` rebases
  rows under each one. Renaming a symlink still moves only tabs opened through
  the link itself.
- **Changes outside the folder** (review finding; human decision
  2026-12-16: allow, but warn). New, Rename and Delete still act on entries
  reached through a followed link to a folder outside the opened folder.
  When the entry's real location (its folder resolved, plus its name) is
  outside the resolved root, Delete's confirmation adds `It is outside
  ROOT, at REAL`, and New and Rename show the warning `Creating outside
  ROOT: REAL` or `Renaming outside ROOT: REAL` in the status line. A link
  that sits inside the folder, and entries inside it, get no warning
  (`changes_outside_the_folder_name_the_real_path`).
- **Round 3 review decisions (dev.18).** These supersede the earlier
  entries where they differ:
  - *Save waits without blocking.* A save in place try-locks the profile's
    file-save lock before taking any claim. If a peer holds it, the save
    keeps the snapshot it captured, shows `Waiting for another save to
    finish` and retries every 20 ms from the event loop, so editing
    continues. This replaces dev.17's blocking wait at admission; the
    rename-versus-save outcomes are unchanged.
  - *Link hops count path components.* A link resolves component by
    component; every symlink met, including folder components and those
    reached after `..`, counts toward the three-hop limit.
  - *Rename follows file links into the renamed entry.* A tab opened
    through a file link whose target lies inside the renamed entry moves to
    the target's new real path. `RetargetPaths` now carries `(old, new)`
    spelling pairs (`Renamed::spelling`).
  - *Reviewed location.* New and Rename are bound to where the folder
    resolved when the field opened. If a link changed meanwhile, Enter shows
    the current warning and a second Enter is needed; the editor refuses a
    request whose folder now resolves elsewhere.
  - *Delete confirms by path.* The unsaved-file list and its confirmation
    identify files by resolved path, so two dirty files with one name count
    as two. A link is located by its resolved parent plus its name.
  - *Quit waits for a running deletion*, showing `Waiting for the delete of
    NAME to finish before quitting`.
  - *Unavailable folder sessions.* Switching to, Move Here or Move All into a
    session whose folder is missing re-lists first and proceeds if the
    folder is back; the editor refuses moves into a missing folder.
  - *Terminal string replies* (OSC, DCS, APC, PM) are consumed, never typed.
    An unfinished one, when input goes quiet or a control key or another
    Escape cuts it short, is replayed as the Alt key and text it was.
  - *Fixture script.* It only removes a ROOT holding its `.ede-accept`
    marker (or an empty directory), and restores write access before
    removing an earlier run.

- Terminal.app / iTerm2 feedback decisions (dev.20). These supersede the
  stage 04 panel appearance and right-click rules where they differ.
  - *Sessions accent.* The Sessions button and its dialogs (Sessions,
    session name, Close Session) use the fixed orange accent (256-colour
    166), so they stay readable next to blue Tabs on light and dark
    backgrounds.
  - *Unfocused selection.* The selected row keeps reverse video while the
    panel has focus; otherwise it is white on dark grey (231 on 240)
    instead of dim, which was low contrast on Terminal.app.
  - *Collapse and reopen tabs (dev.21, open tab moved in dev.23).* A
    two-cell orange tab at the panel's middle row collapses the panel: since
    dev.23 a blank in the panel's last column, then `‹` on the divider in
    line with its line, with the gutter uncolored (dev.21 used the divider
    and the gutter). It is drawn and hit-tested over the end of any tree row
    under it; the header's `[‹]` button is gone and the
    tab takes its place after Folder Options in Tab order. Collapsed, the
    strip shows the same tab with `›` in its outer cell (an orange blank on
    the strip, then the arrow); the whole strip and both tab cells reopen.
    iTerm2 paints its left margin in column 0's background, so the blank
    cell goes on the strip side and the tab reads the same as on other
    terminals. The divider's tab cell is click-only; the rest of the divider
    still resizes. Two cells on purpose: a font that draws the arrow wider
    than one cell stays inside the tab.
  - *Gutter.* Two blank columns separate the panel's divider from the
    document (`GUTTER`); the panel's maximum width and the hide threshold
    account for them.
  - *Name field drawing.* The field clears its cells before drawing, so the
    row label never shows through after a deletion, and only the empty
    cells after the text are underlined, so `_` stays visible.
  - *Right-click opens on the press*, as native menus do, so a terminal that
    reports the release late or after motion still opens the menu. When the
    press ends a name edit by sending it, it only sends it (dev.24): no
    menu opens then or on the release, and a second right-click opens it
    once the answer lands. (Waiting for the release never worked: the
    answer changes the layout generation the release had to match.)
  - *Alerts say Dismiss (dev.21).* An error alert (`Modal::Details`, such as
    an open failure) labels its button **Dismiss**: it closes the alert and
    leaves the failed `!` tab, so Retry refresh can still reach it. About,
    Tab Details, Search Details and the settings diagnostic keep **Close**.
    The button's target is its label's width, so focus no longer highlights
    two blank cells after `>Close<`.
  - *Close Tab in alerts (dev.23).* An alert, or Tab Details, about a tab
    marked `!` (it failed to open, or its file can no longer be read, as
    after an external delete) adds **Close Tab** after Dismiss or Close and
    before Retry refresh. It dismisses the dialog and closes that tab
    through the normal unsaved-changes guard. Since dev.24 an alert carries
    the tab it is about (`Modal::Details(text, Some(tab))`, from
    `Event::TabOpenFailed`), so a queued alert closes its own tab, and an
    alert about nothing in particular (recovery, session close) offers no
    Close Tab; Retry refresh also uses the alert's tab when it names one.
    Tab Details names its own tab; `!` there also covers failed saves,
    which the guard keeps safe. Opened from Tabs, Close Tab closes as Tabs'
    own Close does: when the close stops (Cancel at the unsaved prompt, or a
    failed save) it returns to Tabs; a completed close leaves Tabs closed,
    as Tabs' own Close does. Close Tab is left out first when
    the frame is too narrow for it and what follows (Retry refresh, or a
    live tab's Poll and Refresh); the tab's × still closes it. A deleted file raises no alert by
    itself: the tab shows `!` and the status line reports the refresh
    failure, and Tab Details offers Close Tab.
  - *Delete count wording.* A folder's confirmation says "N files and M
    subfolders"; the counts include everything inside it.
- **Final review** (2026-12-18; findings and checks under
  [Final review and 0.3.0](#final-review-and-030--2026-12-18)). These
  supersede the earlier stages where they differ.
  - *The root under any spelling.* Rename and Delete are refused for the
    opened folder however the row reaches it, and for a folder that
    contains it: a link to its parent shows the root again as
    `to_parent/root`. Rename is also refused for an entry reached through a
    path that leads back into itself. A link's own row can still be renamed
    and deleted. (Stages 03 and 04 refused only the root's own row.)
  - *An unconfirmed session update keeps the rename.* Stage 03 renames the
    entry back when the catalog commit fails. When the new catalog is
    already in place and only its confirmation failed, the rename is now
    kept, tabs follow it, and the status line says `Renamed. The session
    update is not yet confirmed: …`. Rolling back there left the catalog
    naming paths that no longer existed.
  - *Tabs follow a rename wherever they are.* A tab that never loaded
    (`!`), a tab in a session this window has parked, and a tab whose open
    finished around the rename all move to the new path. A Save refused as
    renamed moves its tab, so the next Save works.
  - *Open Folder is a session switch.* It closes Find, revokes the paste
    target and holds the switching guard, as Sessions › Switch and New do.
    A cancelled or failed Open Folder or New session takes its empty
    session back.
  - *Search skips every `.git` entry*, file or folder, at any depth: a
    worktree or submodule pointer is Git metadata too. A folder is walked
    once, at its first tree-order path, and the 100,000-file limit counts
    only files that are searched or skipped for a reason.
  - *Replace All counts what it can change.* A tab that failed to open, a
    read-only tab and a closed tab no longer make the count incomplete; a
    tab still loading does. If the search was invalidated after the count,
    or a tab the count left out has since become editable, Replace All is
    refused with `Results changed; press Replace All again`.
  - *Folder key defaults yield.* A `folder` default steps aside for any
    chord a configuration gives a `global` command, so every 0.2.8
    configuration still loads. If that takes the panel's Cancel, focus or
    Activate keys, the panel uses the `controls` keys for them. A chord the
    file gives a `folder` command itself must still not conflict.
  - *Listing replies.* One tick applies at most 64 listing replies and
    rebuilds the rows once. Lister requests are numbered; a reply asked for
    before a create or rename in its folder is dropped.
  - *New on a loop link* is refused with the loop message, and a name field
    whose row is gone closes with `NAME no longer exists.`
  - *The file system judges length* (approved by the human on
    2026-12-19, in this PR at `0.3.0`). The name field no longer refuses
    names over 255 bytes (stage 03's rule). Limits differ by file system
    (eCryptfs allows about 143 bytes), and a name that is not UTF-8 is
    longer in the field, with U+FFFD (three bytes) for each invalid
    sequence, often a single byte, than the bytes a rename writes: such a
    name could not be renamed, even unchanged. A create or rename that the
    file system refuses with `ENAMETOOLONG` is reported under the field, by
    the folder's limits from `pathconf`: `Name too long.` when only the name
    exceeds `NAME_MAX`; `Path too long.` when only the path, with its NUL,
    exceeds `PATH_MAX` (for a rename, the longer of the old and new paths),
    or when the folder itself is too long to look up; and `Name or path
    too long.` when both or neither do (a limit not reported, or counted in
    other units). Nothing checks the length beforehand; the field still
    holds at most 4,096 bytes. A folder rename can still push paths inside it past
    `PATH_MAX`; their tabs report it when they open or save.
  - *Accepted limitations.* (a) The Sessions pane checks each folder
    session's root on the editor thread; a root on an unresponsive mount
    stalls the window while the pane lists. (b) A tab opened through a link
    loop (`sub/out/root/sub/a.txt`) is rebased once by a rename of `sub`
    and then names a missing path; Save reports it and Save As works.
    (c) A rename that lands while a peer's open is still reading raises
    that open's failure alert before the reload at the new path succeeds.
    (d) Finding aliases for a rename resolves each folder above every
    catalog path under the catalog lock; cost grows with path depth.
    (e) Delete's unsaved-edits list misses a dirty tab reached through an
    alias whose last component is a link out of the deleted folder; that
    file is not deleted. (f) A typed `~` path with `HOME` unset makes Open
    Folder fall back to the highlighted folder. (g) A collapsed folder that
    vanishes keeps its old listing until it is expanded and listed again.
    (h) After a remote page refresh, Search Details can show that tab's old
    count; Replace All is not affected.
- **Coverage review** (approved by the human on 2026-12-20, in this PR at
  `0.3.0`: stability and reliability come first, so every defect found is
  fixed here and every gap gets a test; results under
  [Coverage review](#coverage-review--2026-12-20)).
  - *Unchanged rename (D1).* A Rename whose field still holds the shown
    name, compared before trimming, renames nothing; so does one whose
    trimmed text is the shown text of a name that is not UTF-8.
  - *Worker exit (D2).* When a highlighting worker's pipe closes, ede waits
    up to 500 ms for its exit status, so a memory-limit exit is reported as
    such and not as a generic worker failure.
  - *Overlong sequences (D3).* A terminal sequence over 128 bytes is
    discarded through its final byte and reported as `Unsupported terminal
    sequence`; DEL, text or quiet input also end the discard, so its tail is
    never typed into the document.
  - *Crashed catalog stages (D4).* Startup removes stale
    `sessions-catalog-stage-*` files under the catalog lock. The sweep keeps
    going after an entry it cannot remove, and keeps any stage or instance
    whose owner's liveness cannot be checked.
  - *Stalled terminal copy (D5).* When the terminal accepts nothing for 1
    second, or 10 seconds pass, part way through an OSC 52 copy, ede ends
    the partial sequence with CAN and ST, keeps running and reports
    `Copied internally | Terminal copy failed: terminal not keeping up` (or
    `Cut internally | …`); drawing waits until the tty accepts output, and
    signals and exit codes are unchanged. Before, ede exited 1 and named
    tabs lost unsaved edits. The human kept the wording "not keeping up"
    over "stopped reading", since a very slow terminal is cancelled too. A
    cancel already written when a signal arrives counts as lost output, so
    exit cleanup stays bounded.
  - *Whole characters (D6).* Backspace in Go To, Open URL, the session name
    and Settings fields removes a grapheme cluster; clipped field tails
    never split one and are empty at width 0.
  - *Messages (D7).* An unusable profile reads `Recovery profile at PATH is
    unusable: REASON`; a short or damaged catalog reads `Recovery catalog is
    damaged or truncated; existing data retained`; a file monitor that
    cannot start reads `Cannot start the file monitor: REASON`; an empty Go
    To field asks `Enter a line number`.
  - *Found while testing.* A terminal reporting 0×0 with piped stdin no
    longer stops ede (N1). Below 40×8 the editor is told it has no rows, so
    piped input that ends there is drawn once the window is large enough
    (N2), and a caret reveal asked for with no rows waits for the next
    drawable layout. Clicks and typing in a tab that is still opening add
    `Input ignored until Ready` to the status row (N5). Exit waits up to 200
    ms for capture threads so their working folders under `TMPDIR` are
    removed; a source blocked in I/O can still leave one.

## Validation record

### Cloud pass — 2026-12-16

Linux x86_64 container, Rust 1.100.0, `0.3.0-stage7.dev.1`, ede in tmux 3.x
(`TERM=xterm-256color`) at 80×24 and 40×8 with the fixtures above. Keys came
from `tmux send-keys`. Mouse input was SGR reports written to the pane, so
the terminal's own mouse handling and colors on a real palette were not
exercised. This is not a substitute for A1–A9 on macOS Terminal and Ptyxis.

| Check | Result |
| --- | --- |
| A1 | `ede DIR` opened `proj`. `src` and `other/src` became `src` and `src (2)`. A folder with a file, a folder with `--follow` and a folder with piped stdin each exit 2 with their usage error. |
| A2 | 80×24: 20-column panel, header `[⚙] [‹]`, action row, rules. 40×8: panel and document both drawn, `[+File]` only. Alt+Right widened to 24 columns; Ctrl+B collapsed to the `›` strip and back. |
| A3 | Click on `>` expands, click on a name selects, double-click opens. `big` shows 5,000 rows and `… 200 more not shown`. End and Home in the panel. |
| A4 | Right-click menu at the pointer; New File in `docs` opened `new.txt`. Ctrl+R selected the stem; renaming the open, unsaved tab twice then Save wrote `final.txt`. |
| A5 | Delete on `docs`: `4 files and 0 folders`, Cancel focused; Escape changed nothing. With unsaved edits, the second dialog listed `final.txt in docs`; Delete Anyway removed the folder; the tab kept its edits with `!`, Save reported `Save failed: No such file or directory … Use Save As`. (With the parent folder gone too, Save fails instead of reporting a conflict, as it does for any open file whose folder is removed.) |
| A6 | `links` showed italic names (SGR 3) with dim `→`, `self` and `up` as `→ loop`. Files created and removed from another shell appeared within 4 s. Moving the folder away showed `Folder not found` with **Retry**; moving it back restored the tree with `docs` expanded. |
| A7 | After Quit and plain relaunch, switching to `proj` restored `notes.md`, the scratch text, the collapsed panel, width 24, Show hidden files off and `docs` expanded. |
| A8 | With the folder moved away before launch, Sessions showed `proj  ! Folder not found` without Switch; Enter showed the error; Close Session offered the scratch choices and Move All moved the scratch to `default`. Opening the folder again started fresh. |
| A9 | Current session found 6 matches: the open tab first, then unopened files, hidden files included and files reached through links listed once. Replace All counted `Replace 6 matches in 1 tab and 5 unopened files?`. |

Defect found and fixed: after a save error was scrolled with Down or End,
the next dialog (here the Replace All confirmation) opened scrolled, hiding
its first line, and Home scrolled further down. The scroll position now
belongs to one dialog and restarts at the top for the next, and Home goes
to the top (`dialog_text_scroll_resets_for_the_next_dialog`; removing the
reset fails it).

A full-suite run on Linux failed once in the existing PTY test
`mouse_tabs_overflow_and_stale_release`: the click on **[Tabs]** focused the
button but the pane did not open. Its screen shows `tab-4` joining the strip
after the press, so the release landed on a changed layout and was ignored as
stale, which is the intended behavior. The test now repeats the click until
the pane opens (`click_label_until`); the terminal suite then passed twice.

### Independent review — 2026-12-16

Review under `REVIEW.md` of `e095149..384a6bb` plus the stage 07 change. It
found two issues:

- Rename missed tabs opened through another spelling of the entry. Fixed as
  described under Decisions (`rename_retargets_tabs_opened_through_another_path`,
  `rename_of_a_link_leaves_its_target_and_aliases_wait_for_saves`). Making
  `Renamed::prefix` match only the literal path fails both tests; ignoring the
  spellings found in the catalog fails the first.
- New, Rename and Delete act on files outside the opened folder when they are
  reached through a followed link. The human chose to allow it with a
  warning; see Decisions.

### Second full review — 2026-12-17

At the human's request, a second review of everything since `0.2.8`
(`origin/main...7bec1ba`), on `0.3.0-stage7.dev.6`. Six findings, all fixed:

- An ordinary session redrew the screen on every loop pass while idle:
  `folder_tick` compared the session with a panel that only folder sessions
  have. It now remembers the session it last attached
  (`ordinary_sessions_do_not_redraw_every_tick`).
- Renaming a folder left another folder session opened at or inside it
  pointing at the old path (`Folder not found`) while its tabs moved.
  `RetargetPaths` now moves such sessions' roots too, and a window rebuilds
  its panel when its root moves
  (`rename_moves_folder_sessions_opened_inside_it`; removing the root update
  fails it).
- Two tabs in one session reaching the entry by different spellings would
  both take the new path. The check now refuses the rename before anything
  moves (`rename_refuses_two_spellings_in_one_session`; the catalog's commit
  check also refused it, but only after the rename on disk was rolled back).
- Progress reports from a long delete cancelled any search every 250 ms; only
  the finished delete invalidates search now (`delete_progress_keeps_the_search`;
  invalidating on progress fails it).
- Renaming a file whose name is not UTF-8 wrote U+FFFD bytes for the parts
  shown lossily. The unchanged start and end of the edited name keep the
  original bytes (`lossy_names_keep_their_bytes`).
- Session search measured each match's line and column from the line's start,
  so a long one-line file took time proportional to matches × line length.
  Lines and columns are now measured incrementally
  (`hits_on_one_line_are_measured_incrementally` checks they equal a fresh
  measurement).

### Live acceptance

Pending: macOS Terminal.app and iTerm2, run by the human. On 2026-12-18 the
human deferred them and approved finalizing the stage version after the
dev.25 Ubuntu pass below; the version is `0.3.0-stage7` from then on.

#### Ubuntu 26.10 Ptyxis (UTM) — 2026-12-16

- Revision: started at `b8a03dc` (`0.3.0-stage7.dev.1`). Final checks ran on
  `ddedf69` (`0.3.0-stage7.dev.5`), built with `cargo build --release --locked`.
- Terminal: Ptyxis 50.1 (GTK 4.24.1), Noto Mono 22. Palette `Ubuntu`, dark and
  light interface styles. Sizes 80×24, 40×8 and full screen. A6 was also run
  in tmux 3.7b (`default-terminal tmux-256color`).
- Run by a local Claude session with real keys, clicks, double-clicks,
  right-clicks, wheel and divider drags, sent into the UTM window by macOS
  computer use. Profile and config came from `fixtures.sh` (`EDE_STATE_DIR`,
  `XDG_CONFIG_HOME` under `/tmp/ede-accept`).
- Some fixture extras and "another terminal" changes were made over SSH:
  `docs/caf\351 2.txt`, `binary.dat`, `bad.txt`, `many/m0`…`m69`, the external
  file create, and the tmux root move. The two-window checks used two Ptyxis
  tabs.

| Check | Result |
| --- | --- |
| A1 | Pass after fix. `ede DIR FILE`, two folders, and piped stdin each exit 2 with their usage error. `ede --follow DIR` opened an empty session with "Cannot open this file type" and exited 0; fixed in dev.2, it now exits 2 with `a folder cannot be opened with piped input or --follow`. `ede src` twice gave `src (2)`. Open Folder by mouse gave `src (3)`; by keyboard (F6 to `>Open Folder<`, Enter) gave `proj (2)`. |
| A2 | Pass for the panel; Fail for the status bar in the light palette. At 80×24, 40×8 and full screen, the `[‹]` button, strip click and Ctrl+B collapse and expand, divider drag widens, and Alt+Left/Right resize. In both palettes, panel colors (yellow `>`/`v`, cyan names, magenta `-`, red errors, green/yellow/red buttons, reverse selection) are readable. In the light palette the status bar is blank, see Open below. |
| A3 | Pass. Click on `>` expands, double-click and Enter open, and Enter on an open file focuses its tab. `big` shows `… 200 more not shown`; Home, End and wheel work (the wheel direction is reversed by the host's natural scrolling). Folder Options toggles apply live. `caf�.txt` opens. |
| A4 | Pass; Shift+F10 Blocked. Right-click menu at the pointer. New Folder and New File land in the clicked folder, and the new file opens focused. Inline errors: `Names cannot contain /.`, `todo already exists.` Ctrl+R renames. With `notes.md` dirty in tab B and renamed to `renamed.md` in tab A, B shows `* renamed.md` with edits kept, and Save writes the new path. Case-only rename `Readme_case.md` → `readme_case.md` works on ext4. The non-UTF-8 name renames to `latin.txt` and its tab follows. Shift+F10 is taken by Ptyxis for its own context menu, so it never reaches ede. |
| A5 | Pass. Deleting `caf�2.txt`: Cancel is focused, Escape cancels, and Delete reports `Deleted caf�2.txt.` Deleting `docs`: `4 files and 1 folder`, then `renamed.md in docs`. Escape cancels each; Delete Anyway removes the folder. The tabs keep `!` and their edits. |
| A6 | Pass after fix (Ptyxis and tmux). Links show in italics with a dim `→`, `self` and `up` as `→ loop`, and broken links in red. Changes from outside appear. Moving the root away shows `Folder not found: …` with **Retry**, and Retry restores the expanded tree. Rename and New on `dir_outside` used to show their warning, but the tab's `Ready` replaced it immediately. Fixed in dev.3: `Warning: Renaming outside proj: /tmp/ede-accept/outside/dir/sub` stays while the name is edited. Delete shows `It is outside proj, at …`. |
| A7 | Pass. Scratch in the folder session; Save As to `outside/saved`. Quit asked only about the dirty `renamed.md`. Relaunch and switching to `proj (2)` restored the tabs, scratch, collapsed state, width, options and expanded folders (`links`, `dir_outside`, `sub`). |
| A8 | Pass. With the folder moved away, Sessions shows `! Folder not found` and no Switch; Enter explains. Close Session: Cancel; Save Individually → Save As outside. After the folder is restored, the mark clears on the other session, and its Move All defaults to Move Here. Reopening the folder starts fresh. |
| A9 | Pass after two fixes; one defect open. Current session finds matches in unopened files in tree order. Summary lists binary 1, not UTF-8 1, unreadable 2, and opening a result works. Unopened-file rows were missing when tab rows existed or results grew; fixed in dev.4. Replace All used to open the files but change nothing (`… was not changed: it could not be opened`); fixed in dev.5: `5 occurrences processed; 5 changed documents`, with unsaved tabs and disk unchanged. Capacity refusal: `Replace All would open 70 files, more than the 59 free t…`. In the `default` session, Current session found 4 matches across both scratches. |

Defects fixed (each test failed before its fix):

- dev.2 `9a48f67`: `--follow DIR` from a terminal is a usage error
  (`follow_of_a_folder_is_a_usage_error`).
- dev.3 `165151b`: the outside-folder warning stays in the status line while
  the name is edited (`changes_outside_the_folder_name_the_real_path`,
  extended).
- dev.4 `b3e9ab5`: the result page is fetched again when session results grow
  (`a_page_is_asked_for_again_when_the_result_count_grows`).
- dev.5 `ddedf69`: Replace All changes the files it opens when its scope was
  bound at dispatch
  (`replace_all_changes_the_files_it_opens_when_its_scope_was_bound`).

On each build, `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D
warnings` and `cargo test --locked` (`ulimit -Sn 256`) passed on the Ubuntu
guest. `clipboard_settings_validate_save_and_reload` (the #37 regression guard) did not fail in
any run.

Open:

- After a Replace All, a new Find in the same window shows the earlier
  `Replaced · …` rows while its count reads `70 matches in 70 unopened files`.
  *Cloud follow-up:* reproduced on `e155f12` by replacing `needle`, adding 70
  files containing `needle`, and pressing Find again. This is the existing
  rule that a Find for the same query and scope keeps the replacement
  receipts above the new matches (`find_completion_respects_newer_focus_and_submissions`
  asserts it), and the count names only live matches. Scrolling showed the
  file rows in the cloud run, and a different query clears the receipts. Not
  changed; listed for the human.
- Light palette: the status bar (`STATUS_BAR_STYLE`, white on black, since
  #26) is blank in Ptyxis `Ubuntu` light. That palette draws bright white
  (SGR 97, index 15) almost black. A probe shows `37;40` is readable there
  but `97;40` is not. Status messages, including the outside-folder warning,
  cannot be read. This predates Folders. *Fixed (human decision 2026-12-17):*
  `STATUS_BAR_STYLE` is now ordinary white (`Color::Gray`, SGR 37, index 7)
  on black, for the status bar and the rules; the unit and PTY color checks
  follow it.
- Shift+F10 is Blocked in Ptyxis (see A4).
- On the macOS host, `folder_panel_renames_and_creates_entries`
  (tests/terminal.rs:2862, `missing New Folder` after Shift+F10) fails at
  `b8a03dc` and on every later build, and passes on Linux. It also fails at
  `732e956` and `384a6bb`, so it predates this run.

### macOS UI defects — 2026-12-17

Found in the [macOS UI pass](macos_ui_plan.md); details and reproduction
in [macOS UI findings](macos_ui_findings.md). Each fix lands test-first
with its own commit and dev bump, and is retested through Chrome → ttyd.

Decision (human, 2026-12-17): in a folder session, Save As, Save
Individually and remote-tab Save start at the folder root. Export
Retained Copy and ordinary sessions keep the launch directory.

Supersedes [stage 06](06_session_search.md) wording: the capacity refusal
now reads `Too many files: N need tabs, M free. Close tabs or narrow the
search.`, and a search whose only matches are in unopened files reports
`N matches in M unopened files; none in open tabs`.

| ID | Summary | Cases | Status | Fix | Regression test | Retest |
| --- | --- | --- | --- | --- | --- | --- |
| F1 | Shift+F10 right after rename does not open the menu; terminal test fails on macOS | A4a | Fixed (dev.9) | Cause: `folder_open_menu` silently ignored Shift+F10 while the rename reply was outstanding. The key is now deferred and the menu opens for the renamed entry on the next layout; a failed entry drops it | `context_menu_key_during_a_rename_opens_for_the_new_name` (unit, failed before the fix); `folder_panel_renames_and_creates_entries` (PTY, 8/8 on macOS) | Pass (dev.10, Chrome→ttyd→tmux 80×24): Ren, `notes`, Enter and Shift+F10 sent together opened the menu for notes.md |
| F2 | Empty-session prompt overlaps Find & Replace title at 40×8 | A9a | Fixed (dev.8) | Layout drops Open File / New Scratch targets under the search window | `empty_session_prompt_stays_out_of_the_search_window` (unit, 80×24 and 40×8) | Pass (dev.10, 40×8): title and controls readable, no prompt overlap |
| F3 | Replace All capacity error truncated in footer | A9d | Fixed (dev.8) | Footer fits with `…` (full text in Summary); refusal reads `Too many files: N need tabs, M free. Close tabs or narrow the search.` | `long_footer_message_ends_with_an_ellipsis` (unit, 80×24 and 40×8); `replace_all_refuses_past_the_tab_limit` | Pass (dev.10, 80×24 and 40×8): footer `Too many files: 70 need tabs, 64 free. Close tabs or n…`; Summary shows the full text; disk unchanged |
| F4 | Sessions New/Rename clicks dismissed the dialog (Terminal.app only) | A1a | Deferred: native phase | | | |
| F5 | Find footer starts with “No matches” when unopened files match | A9a | Fixed (dev.8) | Reads `N matches in M unopened files; none in open tabs` | `unopened_matches_are_not_reported_as_no_matches` (unit) | Pass (dev.10, 80×24): `70 matches in 70 unopened files; none in open tabs` |
| F6 | Folder-session Save As starts in launch directory | A7 | Fixed (dev.10) | Save and remote Save start at the window's folder root when it exists; Export and ordinary sessions keep the launch directory. Save Individually follows the window it runs in, so closing a missing or other session falls back to the launch directory. README updated | `save_destinations_start_at_the_folder_root` (unit); `picker_destinations_use_the_launch_directory` | Pass (dev.10, 80×24): scratch F4 opened at the src root while launched from the repository |
| F7 | “File refresh unavailable” status persists after folder returns | A6b | Fixed (dev.8) | A recovered watch replaces its own warning with `Ready` | `refresh_warning_clears_when_the_file_returns` (unit) | Pass (dev.10, 80×24): after moving src away and back the status returned to `Ready` |
| F8 | Home/End scroll the Replace All confirmation down | A9c | Fixed (dev.7) | Replace All Move clamps to `dialog_scroll_limit`; Home/Ctrl+Home top, End/Ctrl+End last line | `replace_all_confirmation_scroll_is_bounded` (unit, mutation-checked); `replace_all_confirmation_home_and_end_keep_fitting_text` (PTY) | Pass (dev.10, 80×24): End/Home kept the first line; overflow at 40×8 covered by unit tests |
| F9 | Low-contrast accents in light palettes | Light | Deferred: native phase | | | |
| F10 | A new Find for the same text kept the previous Replace/Replace All `Replaced` rows above the live matches | A9c | Fixed (dev.13) | Decision (human, 2026-12-17): Replace and Replace All keep their rows; pressing Find again is a new search and lists only live matches. Next and Previous keep the rows. Supersedes the stage 06 rule and the earlier “not changed” note above. README updated | `find_after_replace_all_drops_the_replaced_rows` (unit, failed before the fix); `find_completion_respects_newer_focus_and_submissions` updated | Pass (dev.13, Chrome→ttyd→tmux 80×24): Replace All of needle→thread kept two `Replaced` rows; after adding `c` externally, Find listed only `1:1 c needle` with `1 match in 1 unopened file; none in open tabs`; disk unchanged |

Independent review of `0093cf2..cebdebf` (REVIEW.md, fresh context) found
no high-severity issues. Addressed in dev.11:

- F1: a deferred Shift+F10 is dropped by any later key press or click, by a
  failed or out-of-root answer, and by a dialog or Help opened meanwhile
  (`deferred_context_menu_is_dropped_when_superseded_or_failed`, which fails
  with the input reset removed).
- F8: the confirmation's scroll is clamped on every layout, so a resize or a
  shorter scope never hides its first line
  (`replace_all_confirmation_scroll_clamps_after_resize`).
- F7: the reset leaves a newer message alone
  (`refresh_recovery_keeps_a_newer_message`, which fails with the guard removed).
- F6: a missing folder falls back to the launch directory
  (`save_destination_falls_back_when_the_folder_is_missing`).
- F5: `none in open tabs` precedes the file-limit notice. `No further matches`
  (Find Next without wrap) is unchanged by design.
- Doc comment of `replace_all_scope` restored.

At dev.11 on macOS 27.2.1 arm64: `cargo fmt --check`, `cargo clippy --locked
--all-targets -- -D warnings` and `cargo test --locked` passed (unit 596
passed, 3 ignored; terminal 138 passed, 13 ignored; other suites passed). The
ttyd retest ran on dev.10; the dev.11 changes only narrow F1 and F8 and are
covered by the unit tests above.

Re-review of `cebdebf..31f51d4`: no material issues. Its two nits were
addressed in dev.12: a paste also drops a deferred Shift+F10, and the F5
limit ordering is tested (`unopened_only_summary_keeps_the_limit_notice_last`).
`cargo fmt --check`, clippy and `cargo test --locked` passed at dev.12.

Ubuntu 26.10 guest (arm64, Rust 1.100.0) at `8e72c78` (dev.13), over SSH:
`cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings` and
`cargo test --locked` (`ulimit -Sn 256`) passed: unit 599 passed, 3 ignored;
terminal 139 passed, 13 ignored; other suites passed. A live Ptyxis recheck of
the fixes is left to the native-terminal phase.

macOS at dev.13: A1b and A1c pass (see the [sign-off table](macos_ui_plan.md#sign-off));
`only_the_open_picker_offers_open_folder` guards the Open Folder omission for
Save, Export, Follow and remote Save.

Ubuntu 26.10 live recheck at `98eac7e` (dev.13), Ptyxis on the GNOME desktop,
driven through UTM with real keyboard and mouse events (2026-12-17):

| Case | Result |
| --- | --- |
| F6 Save As in a folder session | Pass: Path started at the folder root |
| F7 refresh warning after the root returns | Pass: status went back to `Ready` |
| F8 Replace All confirmation, End/PageDown/Home | Pass: `Current tab` stayed visible |
| F10 Find after Replace All | Pass: `Replaced` row kept until Find, then `No matches` |
| F5 Current session, matches only in unopened files | Pass: `3 matches in 3 unopened files; none in open tabs` |
| Rename by mouse and typed keys; right-click menu | Pass |
| F1 Shift+F10 after a rename | Blocked: Ptyxis takes Shift+F10 for its own context menu. Right-click works. The PTY test covers the ede side |
| Light style | Same low-contrast accents as F9. The panel rules use the status bar's black background, so they draw as solid bars on a light palette. `main` (0.2.8) does the same |

Pre-existing, not part of this feature: closing Find after a search leaves
`Enter search text or press Find` in the status bar. `main` (0.2.8) does the same.

Light-theme fixes at `de5747f` (dev.14), approved 2026-12-17: the rules, the
folder divider and the status row use the terminal's default colors (they were
gray on black), and every focused control is bold reverse video in the terminal's
default colors (it was a cyan accent). Role colors stay on unfocused buttons.
Tests: `chrome_and_focus_read_on_any_terminal_theme`,
`focused_dialog_buttons_use_reverse_video`, and focus checks added to
`search_action_colors_and_right_edge`; the terminal tests now expect default
colors for the footer, the dividers and the focused header button. macOS fmt,
clippy and `cargo test --locked` pass. Ptyxis on the Ubuntu guest at dev.14,
light and dark styles: the rules draw as thin lines, and the focused `>Cancel<`
in the Open picker shows as clear reverse video. Pass. Option 3 from the review (accent colors that read on light
themes) remains with F9.

### A4c: rename during a pending save

A save finishes in about a millisecond, so this case cannot be timed live. The
evidence is unit tests that pause a save at a fixed point (`SaveGate`).
Approved 2026-12-17.

| Guard | Test | Mutation check |
| --- | --- | --- |
| This window's save is writing a file inside the folder | `folder_rename_waits_for_a_save_in_flight_or_queued` | Removing `saving_for` fails the writing phase |
| This window's save of that file is queued behind another file's | same test (other file outside the folder) | Removing `queued_for` fails the queued phase |
| A peer window's Save As into the folder | `folder_rename_waits_for_a_peer_save_as_into_it` | Removing the reserved-destination check fails it |
| A peer's in-place save, from admission until it ends (F11) | `folder_rename_waits_for_a_peer_save_in_place`, `folder_rename_waits_for_a_peer_save_until_it_completes`, `a_peer_save_in_place_blocks_the_delete` | Skipping the advertisement fails all three; skipping its release fails the follow-up renames |
| The advertisement outlives a released dirty claim | `in_place_save_claim_blocks_retarget_until_released` (registry), `a_clean_tab_keeps_its_save_advertised_until_the_save_ends` | Dropping the claim with the dirty flag fails the registry test |
| The rename runs under the file-save lock | `folder_rename_waits_for_the_file_save_lock` | Skipping the rename's lock fails it |

In every refused case nothing moves. After the saves land the rename goes
ahead, the tabs follow, and the next Save writes the new path without
recreating the old folder. The gated test windows now publish under the
profile's file-save lock, as production windows do; the previous test
windows did not take that lock.

**F11 (fixed in dev.15): a peer's in-place save lost a race with a folder rename.**
Before the fix, a peer's ordinary Save of a file in the folder reserved
nothing, so a rename that took the lock first went ahead. The peer's save then
failed with `Save failed: No such file or directory (os error 2). Use Save As
(F4).` No data was lost, but the message was misleading. Decision (2026-12-17):
make the save block the rename. A save in place now advertises its file path
to peers from admission until it completes, using the same reserved-path field
a Save As uses. It is not exclusive: peers can still edit and save the tab. A
peer's rename or delete of that file or a folder above it answers `Wait for
NAME to finish saving.` The work-state file format is unchanged; an older peer
reads the advertisement as a reserved path. If the release fails, the save's
status says so, and the advertisement lasts until the window exits or saves the
tab again.

**F11 review (dev.16).** A separate review of the dev.15 fix found these
issues; all are fixed or accepted:

| # | Finding | Resolution |
| --- | --- | --- |
| 1 | A peer's in-place save also refused opening or moving that file elsewhere (the reserved-path check matched it) | Only a Save As reservation blocks opening at its path. Test: `in_place_save_claim_blocks_retarget_until_released` opens the file in another session during the save |
| 2 | The rename checked other windows before taking the file-save lock, and released the lock before the catalog update, so a save admitted in between could still lose the race | The rename now takes the lock first and holds it through the check, the disk rename and the catalog update (or its undo), the same order delete already uses. A save under a name the catalog no longer has is refused with `The file was renamed in another window; save again`. Tests: `a_rename_waiting_for_the_lock_rechecks_peer_saves` (it catches the old order about half the time, because which save gets the lock first cannot be controlled; the fixed code passes every run), `folder_rename_waits_for_a_peer_save_until_it_completes`, and the registry stale-path check |
| 3 | A failure while advertising the save could leave a dirty claim the window did not track | The dirty claim is recorded and tracked before the advertisement is made |
| 4 | A peer closing the session mid-save drops this window's advertisement (only after an undo back to clean during the save) | Accepted edge case: it needs a close, an undo and a third window's rename all within one save |
| 5 | A conflict "save a copy" and a peer's queued save do not advertise | Accepted: a queued save is checked when it starts, and a renamed path is then refused as above. Copy saves keep the earlier behaviour |
| 6 | Double period in a failure message | Fixed |

Checks at dev.16: fmt, clippy, `cargo test --locked` pass on macOS. The new
tests passed 10 repeated runs, and mutation checks confirmed each new guard.

**F11 re-review (dev.17).** A second review found no deadlock and no material
issues in dev.16. It noted that no test reliably caught a rename releasing the
lock between the disk rename and the catalog update. A test hook now pauses a
rename at that point (`after_disk_rename`, test builds only).
`a_save_started_mid_rename_waits_and_is_refused_as_renamed` showed that a save
started in that gap failed on the half-moved folder with `No such file or
directory` before it reached the lock. Fix: a save in place now waits for the
file-save lock when it is admitted. It then sees either the old name, and the
rename is refused, or the new one, and the save is refused with `Save failed:
The file was renamed in another window; save again.` (no Save As advice for
this or any other "another window" refusal). The test fails every run if the
admission wait is removed or if the rename releases the lock early.
`a_rename_waiting_for_the_lock_rechecks_peer_saves` was removed: the hook test
supersedes it, and its outside lock holder would now deadlock with the
admission wait.

### Light-theme accents (dev.17)

Decision (2026-12-17): replace the theme-repainted cyan and yellow foregrounds
with fixed shades from xterm's 256-colour cube. Cyan becomes blue 32 (#0087d7):
folder names, picker directories, Tabs, Switch, Replace Next and the Tabs
border. Yellow becomes orange 166 (#d75f00): folder markers, Ren and Rename,
Move, Session Rename, Replace All, its confirmation, and picker separators.
Each keeps at least 3:1 contrast on black, #1e1e1e, #f5f5f5 and white
(`accents_are_fixed_shades_that_read_on_light_and_dark`). Background highlights
(black on cyan or yellow) and user-configurable syntax colours are unchanged.
The colour tests and terminal tests now expect the new shades. The README
describes them.


Ptyxis on the Ubuntu guest at dev.17, dark and light styles: folder names and
picker directories show blue, folder markers and path separators orange, all
clearly legible in both. Pass.

### Round 3 review fixes (dev.18) — 2026-12-17

The round 2 review of `79d06d7` (`tmp/feat_folders_final_bugs.md`, not part
of the crate) listed F01–F28 (F20 already fixed), O01–O03, a pending native
observation, and testing gaps T01–T12. Each was confirmed against the code
and fixed test-first: the new or extended test failed before the change,
except T04 and T12, which pinned behaviour that already held, and F22–F24,
which are spec and script corrections. The file records each item's fix and
test. Guards protecting user data were checked by deliberately breaking
them (the guard disabled, the named assertion failing): poll rotation (F27),
link rechecks (F10), alias filtering in Replace All (F28), the idle footer
(O02), the picker root (F12), the missing-folder move refusal (F13), peer
Save As destinations (F25), file-link retargeting (F04), the reviewed
location (F01), the rename rollback (T03) and the claim release (T04).

New terminal tests: `folder_root_loss_preserves_a_dirty_tab` (T12) and
`sessions_new_and_rename_clicks_open_their_forms_at_80x24` (macOS F4; each
click sent with any-motion reports as Terminal.app sends them). Both passed
three consecutive runs. F4 did not reproduce; a physical-mouse check in
Terminal.app is still pending, since this session's background control
could not deliver mouse reports to Terminal.app.

F4 browser recheck at dev.18: ttyd 1.7.7 on loopback, opened in the
Claude desktop app's built-in browser (Chromium), 124×47 grid, with the
fixture from the macOS findings' "Chrome via ttyd" recipe and the
non-default `src` session active. Menu → Sessions → Sessions, then a click
on Rename opened the Rename session form with `src` prefilled; Cancel,
the same menu path, and a click on New opened the New session form with
an empty name. Opening Sessions from the header's `[src]` button and
clicking Rename also opened the prefilled form. Pass.

F4 native recheck at dev.18 on the Ubuntu guest (Ubuntu 26.10 arm64, UTM,
Ptyxis 50.1, default size): the same steps with real pointer clicks through
the UTM display, non-default `src` session active. Menu → Sessions →
Sessions → Rename opened the prefilled form; Cancel, the same path → New
opened a blank form; the header `[src]` button → Rename opened the
prefilled form. Pass. Terminal.app and iTerm2 remain unchecked.

The fixture script was checked on macOS with `sh` and `dash`: an unrelated
ROOT (directory, file or symlink) is refused and kept, an empty one is used,
and two consecutive runs on one ROOT succeed. `shellcheck -s sh`
(shellcheck-py) is clean.

**Independent review (dev.18).** A separate reviewer following `REVIEW.md`
checked the diff against each item's expected behaviour. Findings and
outcomes:

| # | Finding | Outcome |
| --- | --- | --- |
| 1 | A control byte or a non-ST ESC cut a typed "string" short and dropped its keys (Escape, `Please`, Enter in one read lost `Please`) | Fixed: the cut string is replayed as Alt plus its keys before the byte is decoded; test extended, fails before |
| 2 | Skip mode for an overlong string survived input going quiet | Fixed: `expire` ends it; test extended, fails with the reset removed |
| 3 | Saving again while a save waits for the lock merged into it and saved the older captured revision, so Quit asked twice | Fixed: the waiting save drops its captured text and saves the latest; `a_save_waiting_for_the_lock_keeps_the_window_responsive` extended, fails before |
| 4 | Each 20 ms retry rewrote the tab's status; a waiting save holds the FIFO for other tabs | Status fixed (set once per wait). The FIFO wait is accepted: saves stay ordered and the wait is a peer's save |
| 5 | `open_failed` was never cleared and was also set by failed refreshes of loaded tabs | Fixed: set only for a tab that never loaded, cleared when document info arrives |
| 6 | Alias filtering stats every session tab on the editor thread; an atomic save changes the inode | Accepted for this stage: one metadata read per session tab per search step; a replaced inode falls back to path matching, the behaviour before F28 |
| 7 | New File's cleanup could remove an empty file a peer wrote in the same instant | Fixed: cleanup removes the file only if its device and inode are the ones created |

Checks at dev.18 on macOS 27.2.1 arm64, Rust 1.100.0: `cargo fmt`, `cargo
clippy --locked --all-targets -- -D warnings`, and `cargo test --locked
--no-fail-fast` pass: 856 passed, 17 ignored, including 140 terminal tests.
On the Ubuntu guest (Ubuntu 26.10, Linux 7.3 aarch64, Rust 1.100.0,
`ulimit -Sn 256`), `cargo fmt --check`, `cargo clippy --locked --all-targets
-- -D warnings` and `cargo test --locked --no-fail-fast` pass: 860 passed,
18 ignored, including 141 terminal tests. (The first attempt failed to build
on a full guest disk; `cargo clean` freed 20 GB of stale build output.)
Not rerun at dev.18: the full Ubuntu Ptyxis live pass beyond F4, and
physical input in Terminal.app and iTerm2.

### CI flakes (dev.19) — 2026-12-18

The macOS CI job failed intermittently on two terminal tests, at dev.17 as
well as dev.18 (runs 50199636656, 50211011252, 50214090032, 50219785768,
50235336794); both passed locally.

- `saving_a_remote_tab_switches_it_to_the_local_copy` expected `Saved local
  copy as copy.rs` but saw `Ready`. Cause: the copy's report reached the
  status line before the local copy finished loading, and the load's
  `Ready` replaced it. Fix: the report is kept for the tab
  (`TabState::loaded_message`) and shown when its load completes.
  `saving_a_remote_tab_replaces_it_with_the_local_copy` now checks the tab's
  status after the load and fails without the fix.
- `settings_diagnostic_opens_and_returns_to_settings` panicked locating
  `[Details]` right after a resize to 40×8. The screen text matched across a
  soft-wrapped row from a frame drawn at the old width, so no single row
  held the label. Fix (test harness): `label_position` waits for the label
  in one row, and the test repeats its click until Settings Details opens.

### Terminal.app / iTerm2 feedback (dev.20) — 2026-12-18

Findings from a hand check on Terminal.app, iTerm2 and Ubuntu Ptyxis.

| # | Finding | Outcome | Check |
| --- | --- | --- | --- |
| 1 | Sessions button dark blue, unreadable | Orange accent | `buttons_borders_and_highlights_use_role_colors`, Sessions and Close Session border tests, PTY `workspace_header_buttons_are_spaced_colored_and_reachable` |
| 2 | Unfocused selection dim, low contrast | 231 on 240 | `an_unfocused_selection_stays_readable` |
| 3 | Collapsed reopen arrow too small | Bold orange markers | collapsed strip layout test |
| 4 | No space between panel and text | Two-column gutter | `layout_reserves_the_panel_columns_at_each_size`, `width_rules_follow_the_terminal`, `pointer_presses_in_the_panel_never_move_the_caret` |
| 5 | Right-click does nothing in iTerm2 | Menu opens on the press. Root cause was iTerm2: with mouse reporting on it still keeps right-clicks for its own menu (a raw `cat -v` with 1000/1006 got no report). Enabling Settings › Pointer › "Right click reported to apps, does not open menu" fixed it on the user's Mac; README documents the setting | `the_context_menu_opens_on_the_right_press`; `context_menu_opens_by_right_click_and_shift_f10` updated |
| 6, 7, 9 | Rename Backspace left stale characters (`abcd.txtx`); `_` invisible | Field clears its cells; text not underlined | `a_rename_from_the_menu_edits_and_commits_the_field`, PTY `folder_panel_menu_rename_edits_and_commits` (saw `- a_b.txttxt` before the fix) |
| 8 | Enter after a rename opened the file | Not reproduced: Enter commits and opens nothing. Most likely the stale drawing (6, 7) made the rename look unconfirmed, and a second Enter opened the renamed file from the tree | PTY test renames by menu and by `[Ren]` and checks no tab opens; `editing_keys_stay_in_the_name_field`, `the_ren_button_renames_the_clicked_row` |
| 10 | "4 files and 1 folder" | "subfolder(s)" | delete unit tests and PTY delete test |

Each new or changed test failed against the old code for the expected
reason before the fix. macOS: `cargo fmt`, `cargo clippy --all-targets -D warnings`
clean; `cargo test --locked --no-fail-fast` all passed (lib 643, terminal 141,
13 ignored as before). Pending: a hand recheck on Terminal.app and iTerm2.

### Collapse and reopen tabs, Dismiss alerts (dev.21–dev.23) — 2026-12-18

On iTerm2 the dev.20 collapsed strip showed two orange markers, and the
top marker's arrow spilled into an orange-looking second cell that did not
respond. dev.21 replaces the markers and the header `[‹]` with one two-cell
tab on the divider (open) or strip (collapsed).

| Check | Result |
| --- | --- |
| `the_collapse_tab_peeks_out_of_the_divider` (new): tab cells, colors, hits, divider above and below still resizes, header has no `‹`, focus is reverse | Failed before (Collapse was the header button), passes |
| `layout_reserves_the_panel_columns_at_each_size`: collapsed tab is `› ` in orange across strip and gutter, only one tab, both cells reopen | Failed before (second cell not orange), passes |
| `mouse_selects_toggles_opens_scrolls_and_resizes`: either tab cell collapses and reopens | Failed before (`cell 1`), passes |
| PTY `folder_panel_tabs_collapse_and_reopen` (new): click the gutter cell of `‹ `, then `› ` | Passes |
| Tab order: Folder Options, collapse tab, actions, tree | Unchanged test passes |
| (dev.23) Open tab moved left: blank in the panel's last column, `‹` on the divider, gutter uncolored; covers and wins over a tree row at that row; Tab order made explicit (`next_folder`) since the tab is now added last. `the_collapse_tab_sits_on_the_divider` (replaces `..._peeks_out_of_the_divider`) and PTY `folder_panel_tabs_collapse_and_reopen` | Unit test failed before (tab at the divider and gutter), both pass |
| (dev.22) Collapsed tab reordered to blank then `›` after an iTerm2 check showed the margin fill to the left of `› ` as a third orange cell; `layout_reserves_the_panel_columns_at_each_size` and PTY `folder_panel_tabs_collapse_and_reopen` updated | Layout test failed before the swap (`›` at column 0), both pass |
| `details_buttons_name_what_they_do_and_fit_their_label` (new): alert shows `>Dismiss<`, About `>Close<`, no highlight past `<` | Failed before (`>Close<  `), passes |
| PTY `an_open_failure_alert_is_dismissed` (new): double-click a binary file, `>Dismiss<` with no trailing highlight, Enter leaves `! blob.bin` | Passes |
| (dev.23) `dialogs_about_a_failed_tab_offer_close_tab` (new): no Close Tab without `!` or on About; Dismiss, Close Tab, Retry refresh in order; Tab reaches it; it dismisses and guards the close of the active tab, or of the parked tab Tab Details describes | Failed before (no button), passes |
| (dev.23) PTY `an_open_failure_alert_is_dismissed` extended: `[Close Tab]` shown; on a second binary file it closes that tab and keeps `! blob.bin` | Passes |

Pending: a hand check on iTerm2 and Terminal.app.

### Full-PR review (dev.24) — 2026-12-18

Four independent reviewers (REVIEW.md) covered the whole PR diff against
`origin/feat/folders` at 36a665b: panel UI and app layer; create, rename
and save; delete and the recovery catalog; search and terminal input.

| Finding | Severity | Fix | Check |
| --- | --- | --- | --- |
| A link named like its target (`app/shared -> ../lib/shared`, `mirror/a.txt -> ../foo/a.txt`) made its parent count as a spelling of the renamed entry: renaming `lib`/`foo` moved unrelated rows (including dirty ones) and re-rooted folder sessions. Found by two reviewers | High | `Renamed::prefix` accepts a head only if it resolves to the renamed entry; otherwise the link's own path is replaced by where it now leads | `a_same_named_link_does_not_make_its_parent_an_alias`, `a_same_named_link_does_not_retarget_its_folder`, `a_same_named_link_does_not_move_its_folder_session`: all failed before, pass |
| Close Tab on an alert closed the active `!` tab, not the one the alert named (queued open failures), and appeared on unrelated alerts | Medium | Alerts carry their tab (`Event::TabOpenFailed`, `Modal::Details(_, Option<TabId>)`) | `close_tab_on_a_queued_alert_closes_the_tab_it_names`; `dialogs_about_a_failed_tab_offer_close_tab` extended (unrelated alert offers none); both fail with the old active-tab target |
| Close Tab from Tabs → Details did not return to Tabs after a cancelled prompt | Low | One-tab Tabs close batch (`close_tab_from_tabs`) | `close_tab_from_tab_details_returns_to_tabs`: fails with plain `close_tab` |
| Close Tab crowded a live tab's Poll and Refresh out of Tab Details | Low | Fit check counts what follows Close Tab | `close_tab_never_crowds_out_live_source_buttons`: fails with the old check |
| A right-press that sent a pending name never opened the menu on release, contrary to the dev.20 text | Low | Behavior made explicit: the press only sends; a second right-click opens the menu | `a_right_press_that_sends_a_name_opens_no_menu` |
| Delete opened the confirmed folder by name without checking the opened descriptor, so a folder renamed into its place between the check and the open could be emptied (pre-existing, narrow) | Low | `fstat` of the opened folder must match the confirmed identity | `emptying_refuses_a_folder_swapped_in_after_the_check`: failed before, passes |
| A remote copy's pending load report outlived a failed load | Low | Cleared in `shared_open_failed` | `a_failed_load_drops_the_pending_load_report`: failed before, passes |
| New File's take-back of its empty file when no tab can be admitted was untested | Test gap | — | `new_file_without_a_tab_takes_back_its_empty_file` (path reserved by a waiting Save As); removing the cleanup fails it |
| An overlong unterminated terminal string being skipped swallowed a bracketed paste that followed it | Low | An Escape that does not start ST ends the skip and is decoded normally | `a_skipped_overlong_string_does_not_swallow_a_paste`: failed before, passes |
| (re-review) No test checked that the editor names the tab in a failed shared load's alert | Test gap | — | `a_failed_shared_load_names_its_tab`: emitting `OpenFailed` instead fails it |
| PTY timing: `folder_panel_menu_rename_edits_and_commits` slept 200 ms before clicking [Ren] (fails at 0 ms); `folder_root_loss_preserves_a_dirty_tab` relied on a 150 ms pause between Escape and Ctrl+Z | Flake risk | Wait for the selected row's redraw; focus the document by clicking at the caret instead of Escape | Both pass 3 of 3 |

Deferred test gaps (code correct, no failure hook without test-only
production seams): the dev/ino condition of that take-back (needs a file
swapped between create and cleanup), and releasing the in-place save
advertisement when `submit` fails after admission (needs a refused
submit). Reviewers' mutation checks on every other changed data guard
killed the mutant.

A reviewer re-checked the rename, delete and Close Tab fixes at b06af95:
real aliases (other root spelling, `..`, symlinked folders, missing
tails) still match; dangling or missing heads return no alias without
panicking; mutating each new guard fails its test. (The re-review also noted that
a failed reopen in a window without a shared profile names no tab; every
production window has one, since ede exits when its profile cannot open,
so this arises only in legacy test fixtures.)

Remaining limitations and open questions from the review:

- A terminal string reply split by a pause of 40 ms or more (for example
  over a jittery SSH link) is still replayed as typed keys, as the
  terminal-string decision says. Before this PR every reply was typed.
- Resolved (dev.25, the human chose to add the notice): a Replace All count
  stopped at the 100,000-file limit stays confirmable, and `Counts::limited`
  adds a second line to the confirmation, `Searched the first 100,000
  files; later files are not changed.` Checks:
  `a_count_stopped_at_the_file_limit_is_marked_limited` (editor, with a
  one-file limit) and `replace_all_in_a_folder_session_counts_before_confirming`
  (confirmation text, absent when not limited); both failed before.
- `click_label_until` repeats its click after 500 ms; on a heavily loaded
  runner a late redraw could make the repeat land on the new screen. It
  passed six runs under a CPU hog on every core.

### Ubuntu 26.10 Ptyxis (UTM), dev.25 — 2026-12-18

- Revision `66209b6` (`0.3.0-stage7.dev.25`), `cargo build --release
  --locked`. Ptyxis 50.1 (VTE 0.84.1), Noto Mono at sizes giving 161×47,
  105×31, 104×31, 96×28, 82×24 and 41×12, plus 39×11 for the size notice.
  Dark and light interface styles. Fixtures from `fixtures.sh`; extra files
  and "another terminal" changes over SSH. Run by a local Claude session
  with keys, clicks, double-clicks, right-clicks and a divider drag sent
  into the UTM window by macOS computer use; terminal input was logged with
  `script -I` to tell ede behavior from input-injection faults.
- Suite on the guest (4 cores, Rust 1.100.0): `cargo fmt --check` and
  `cargo clippy --locked --all-targets -- -D warnings` clean; `cargo test
  --locked` 883 passed, 0 failed, three runs in a row and once more with
  `--test-threads=8` under four busy-loop CPU hogs. Ignored probes in
  release: `interactive_resource_and_incorporation_measurements` passed;
  `large_refresh_storage_measurements` passed with `TMPDIR` on disk (on the
  4.6 GB `/tmp` tmpfs it stops with `insufficient working disk space`, by
  design); `legacy_executable_refuses_upgraded_profile` passed against an
  0.1.8 build from `f94760d`.

| Check | Result |
| --- | --- |
| Panel tabs (dev.21–23) | Pass. Clicking the blank orange cell of the open tab collapses; the collapsed strip's blank cell and its `›` cell each reopen; Ctrl+B toggles; the tab follows a divider drag; in the light style the tabs and the unfocused selection (white on dark grey) read clearly. |
| Sizes | Pass. 161×47, 105×31, 82×24 and 41×12 lay out; 39×11 shows `Resize to 40x8`. At the default panel width the action row drops **Del** (stage 02 design); Delete, the menu and the forward-Delete key still reach it. |
| Right-click and menu rename (dev.20, dev.24) | Pass. The menu opens at the pointer on press; Rename from it edits the stem; typed text and Backspace edit the field; Enter commits without opening the file. A right-press during an edit only commits it; the next right-press opens the menu. |
| Delete (A5) | Pass. Folder count line (`3 files and 0 subfolders`, `1 file and 1 subfolder`), Cancel and Escape back out, **Delete** by click and by keyboard removes the folder; a folder holding a dirty tab asks **Unsaved edits**, **Delete Anyway** removes it, and the tab keeps `*!` and its edits. |
| Alerts and Close Tab (dev.21–24) | Pass. Opening `blob.bin` shows `[Dismiss] [Close Tab] [Retry refresh]`; Close Tab closes the `!` tab. A file deleted from outside marks its tab `!`; Tabs → Details offers Close Tab, which closes it. |
| A3 | Pass. Click and double-click open; Enter on an open file switches to its tab; the panel keeps focus after opening from it. |
| A4 rename with a dirty tab | Pass. `docs` → `docz` with `mynotes.md` open: the tab stays clean of `!` and Save writes `docz/mynotes.md`. |
| A6 | Pass. Links in italics with `→`, `self`/`up` as `→ loop`, broken link red. Moving the root away shows `Folder not found: …` and **Retry**; moving it back restores the tree with `links` still expanded. |
| A7/A8 | Pass. Quit asks Save / Discard / Cancel for each of six unsaved tabs. With `vanish` moved away, Sessions shows `! Folder not found`, Rename and Close Session but no Switch, and Enter explains; after it is restored the mark is gone on reopening Sessions. Switching to `proj (3)` restores its tabs and expanded folders. |
| A9 and the limit notice (dev.25) | Pass. Current session Replace All with 100,050 extra files: `Replace 4 matches in 0 tabs and 4 unopened files?` then `Searched the first 100,000 files; later files are not changed.`; without them, 6 matches and no notice. Confirming opens six unsaved tabs (the readme through its first tree-order path, `links/c1`, as stage 06 specifies); disk unchanged. |

No ede defect was found. Input-injection faults, confirmed in the `script
-I` log and not ede behavior: a click without a preceding pointer move
reports the guest pointer's previous cell (an early "Delete click closes the
dialog" was such a click landing outside it); pointer moves to the right
part of the screen did not reach the guest, so controls there were used by
keyboard; Shift+minus produced no character in any program (`showkey -a`
saw only `-`), so underscores were not typed live (the PTY test
`folder_panel_menu_rename_edits_and_commits` covers them); the tool's
"Delete" key sends DEL (Backspace); an Escape sent immediately before
Ctrl+H arrives within 40 ms and reads as Alt+Ctrl+H, as designed.

Notes for the human (pre-existing wording, not changed):

- The folder count reads `0 subfolders` when there are none (asserted by
  existing tests).
- **Unsaved edits** says the edits "will be lost", yet the tabs keep them
  after the delete (marked `!`); only the files on disk are gone.
- After **Delete Anyway**, the tab's refresh error replaces `Deleted …` in
  the status line at once.


### Final review and 0.3.0 — 2026-12-18

At the human's request, an extra review of the whole PR
(`origin/main...94330a0`, `0.3.0-stage7`) before the version is finalized.
Six independent reviewers followed `REVIEW.md`, one per area: folder
sessions and the catalog; the side panel and input; create, rename and
delete; the tree, links and outside changes; session search; and tests,
CI reliability, README and release readiness. Each reproduced its findings
with failing tests in an isolated copy. None was Critical or High. Fixes
were made test-first by separate implementers, one per area, and the
reviewers of the panel, tree, rename/delete and search areas then
re-reviewed the fixes for their area on the resulting revision.

Each regression test failed before its fix for the reason given, unless
marked *gap* (the behaviour already held and a deliberate break of the
guard now fails the test) or *new* (added with the fix).

**Folder sessions and the catalog**

| Finding | Severity | Fix | Check |
| --- | --- | --- | --- |
| Open Folder left a session behind when the attach step failed or was cancelled (also New session) | Low | A cancelled request creates nothing; a lost attach race is retried as at startup; a failed attach closes the still empty session | `a_cancelled_open_folder_leaves_no_session_behind` (left `["default", "project"]`); removing the take-back fails it |
| Open Folder was not treated as a session switch: Find stayed open over the new session, no switching guard, no paste-target revoke, path not charged to the queue budget | Low | Handled as Switch and New session are | `open_folder_closes_find_like_other_session_switches` |
| A panel save refused as the window left its session was dropped, and the new session's panel was marked unsaved in its place | Nit | The parting save waits and is offered again for its own session | `a_refused_parting_save_is_offered_again_for_its_session` (`the new panel was marked unsaved`) |
| Doc comments had drifted from `Editor::submit`, `ui::button` and `Claim::destination` | Nit | Reattached | — |

**Side panel and input**

| Finding | Severity | Fix | Check |
| --- | --- | --- | --- |
| A click that cancelled a name field acted on the row that moved under the pointer: the wrong row was selected, expanded or given the context menu | Medium | The pressed row is found again by its entry after the cancel | `a_click_that_cancels_a_name_acts_on_the_clicked_row`; disabling the remap fails it |
| Cancelling New File or New Folder left the selection on another row | Medium | The selection returns to its entry when the draft row goes | `cancelling_a_new_name_restores_the_selection` |
| The Delete confirmation could stay in "checking" for ever when another window closed the session | Medium | The context menu and the confirmation close with their panel; the request is built before the stage changes | `panel_dialogs_close_when_the_session_goes_away` |
| An outside change snapped a wheel-scrolled tree back to the selection | Low | The top row's entry is kept across a listing change | `an_outside_change_keeps_a_wheel_scrolled_view` |
| A divider drag whose release was lost stayed armed | Low | A drag ends on any press, on focus loss and under a dialog or Help | `a_lost_release_does_not_leave_the_divider_armed` |
| The `folder` key context rejected 0.2.8 configurations that give a global command one of its default chords | Low | See Decisions, *Folder key defaults yield* | `folder_defaults_yield_to_a_global_override_on_any_chord`, `folder_recovery_keys_follow_controls_when_globals_take_them`, `explicit_folder_shortcuts_that_conflict_are_rejected`, `folder_command_defaults_yield_to_global_overrides` |
| The wheel or a resize silently discarded a name being typed | Low | The field's row is kept in view | `scrolling_and_resizing_keep_a_name_being_typed` |
| Enter right behind a paste committed the name without the pasted text | Low | Name edits and Enter queue behind a pending paste, as other fields do | `keys_and_enter_behind_a_paste_wait_for_the_pasted_name` |
| A create or rename the busy queue refused left the panel blocked | Low | The refusal is answered to the panel | `a_refused_folder_entry_request_is_answered_to_the_panel` |
| Widening at the cap shrank the saved width | Nit | Stored only when the displayed width changes | `widening_at_the_cap_keeps_the_saved_width` |
| Shift+F10 anchored on an off-screen selection; the wheel scrolled under the collapsed strip; three panel commands sat under "Other" in Settings; stale doc comments | Nit | Fixed | `the_keyboard_menu_follows_a_selection_scrolled_out_of_view` (*new*) |
| (re-review) Panel request ids restarted with every panel: a late answer to a delete started in the panel that was left could be taken for the new panel's delete | Low | Ids continue across the window's panels | `request_ids_are_not_reused_across_panels` (`left: 1, right: 1`) |
| (stress) An open failure's alert that arrived before the screen marking its tab `!` never showed **Close Tab**: the layout signature left the offer out, so the alert kept its first buttons (PTY `an_open_failure_alert_is_dismissed`, 3 in about 70 loaded runs) | Low | The signature of an alert and of Tab Details includes the Close Tab offer | `close_tab_appears_when_the_mark_follows_the_alert` |
| (re-review) A paste on its way to a name field the panel closed itself stayed armed | Nit | Revoked with the field | — (by reading) |

**Create, rename and delete**

| Finding | Severity | Fix | Check |
| --- | --- | --- | --- |
| The opened folder could be renamed or deleted through a link to its parent (`to_parent/root`): Delete removed the whole folder, Rename left every tab and the session on a missing path | Medium | Refused in the editor by resolved path, also for a folder that contains the root; the panel dims Rename and Delete for such a row | `the_root_cannot_be_renamed_through_a_link`, `an_entry_is_not_renamed_through_a_path_that_leads_back_to_it`, `the_root_cannot_be_deleted_through_a_link`, `the_root_reached_through_a_link_cannot_be_renamed_or_deleted`; eight deliberate breaks of the guards each fail a test |
| A tab that failed to open kept its old path after a rename in the renaming window | Medium | Its path is rebased | `rename_moves_a_tab_that_failed_to_open` |
| A dirty tab in a session the window had parked did not follow a peer's rename; every Save failed with "save again" | Medium | Parked rows follow on poll, and a Save refused as renamed moves its tab | `a_parked_dirty_tab_follows_a_peer_rename`, `a_save_refused_as_renamed_retargets_its_tab_for_the_next_save`; the stale-path refusal still fails its test when removed, so Save never writes the old path |
| A peer tab whose open finished around a rename kept the old path | Low | The loaded document follows its row | `an_open_finished_before_a_rename_does_not_restore_the_old_path`, `a_peer_tab_opening_during_a_rename_loads_the_new_path` |
| Alias matching missed a path whose last component is a link | Low | The longest leading part that resolves to the entry is the alias | `an_alias_path_ending_in_a_link_follows_its_folder`; the three same-named-link tests are unchanged |
| A case-only rename between two hard links reported success and renamed nothing | Low | Refused when the folder lists the new spelling as its own entry | `case_rename_between_two_hard_links_is_refused`, `case_only_rename_of_a_hard_linked_file_works` |
| Rolling back after an unconfirmed catalog publication left catalog and disk disagreeing | Low | See Decisions, *An unconfirmed session update keeps the rename* | `an_unconfirmed_catalog_update_keeps_the_rename` |
| A tab already at the new name was reported as `Invalid rename paths` | Nit | `A tab for NAME is already open.` | `rename_onto_a_link_with_a_tab_says_the_tab_is_open` |
| Untested guards: the same-file condition of a case-only rename; a tab already at the new path; a tab still opening | Test gap | — | `case_differing_names_of_two_files_are_not_replaced`, `rename_onto_a_path_with_a_tab_is_refused`, `rename_waits_for_a_tab_that_is_still_opening` (*gap*; each fails when its guard is removed) |

**Tree, links and outside changes**

| Finding | Severity | Fix | Check |
| --- | --- | --- | --- |
| A folder renamed while its listing was outstanding showed `loading…` for ever | Medium | The renamed folder is asked for again; a reply for a folder the tree holds nothing for is ignored | `a_rename_while_listing_asks_for_the_folder_again`, `a_rename_replaces_a_stale_listing_at_the_new_name`, `a_rename_while_a_listing_is_outstanding_still_lists_the_folder` |
| One tick applied every queued listing and rebuilt all rows per reply: seconds on the input thread with many expanded folders (8.4 s for 1,500 folders in a debug build) | Medium | At most 64 replies a tick and one rebuild (39 ms for the same case) | `polling_is_bounded_and_off_the_input_thread`, rewritten without a clock: with the worker held nothing is applied; with 250 replies queued one tick applies 64 and rebuilds once |
| New File or New Folder on a `→ loop` row opened a name field no row could show, then dropped it with focus in the document | Low | Refused with the loop message; a field whose row is gone closes with a message | `new_on_a_loop_link_is_refused_with_the_reason`, `a_menu_for_a_vanished_entry_opens_no_name_field` |
| A parent listing read before a rename and applied after it collapsed the renamed folder | Low | Numbered requests; older replies for that folder are dropped | `a_listing_read_before_a_rename_does_not_collapse_the_folder` |
| An awaited new entry that never got a row stayed awaited | Nit | Given up when its folder's later listing lacks it | `an_awaited_entry_missing_from_its_listing_is_given_up` |

**Session search**

| Finding | Severity | Fix | Check |
| --- | --- | --- | --- |
| One tab that failed to open, or a read-only stream still receiving data, made every Replace All count incomplete, so Replace All in Current session could not run | Medium | See Decisions, *Replace All counts what it can change* | `a_failed_tab_does_not_make_the_count_incomplete`, `a_growing_stream_does_not_make_the_count_incomplete`, `a_tab_still_loading_keeps_the_count_incomplete` (*gap*: treating a loading tab as harmless fails it), `an_updated_page_does_not_make_the_replace_all_count_incomplete` |
| A `.git` file (worktree or submodule pointer) was searched and rewritten by Replace All | Low | Every entry named `.git` is skipped | `git_pointer_files_are_skipped`; skipping folders only fails it |
| A tab-search error during the folder scan left Find busy for ever and lost the reason | Low | Busy is computed in one place and ends with the scan; the reason is kept | `a_stopped_tab_search_ends_with_the_scan_and_keeps_its_reason` |
| Busy dropped during the scan whenever a highlight pass started, so Escape closed Find instead of stopping the walk | Low | Same single computation | `busy_stays_set_while_the_scan_runs_through_a_highlight_pass` |
| Files reached again through folder links used up the file limit; linked folders were walked once per path | Low | A folder is walked once, by identity | `link_duplicates_do_not_use_up_the_file_limit`, `a_folder_is_walked_at_its_first_tree_order_path` |
| A cancelled Replace All said its files had "changed since the search" | Low | `… was not changed: Replace All stopped` | `a_cancelled_replace_all_does_not_say_its_files_changed` |
| A confirmed folder Replace All arriving after the search was invalidated ran on the open tabs only | Low | Refused | `a_replace_all_after_the_search_was_invalidated_is_refused`; restoring the old return fails it |
| A tab the count had left out could be replaced, uncounted, once it became editable (found while fixing the first row) | Low | Refused | `a_tab_that_became_editable_after_the_count_is_not_replaced_uncounted`; disabling the guard fails it |
| In a folder session with no tabs, choosing a result by keyboard moved focus to the document | Low | Focus stays in the results list | `the_first_tab_opened_from_the_results_list_leaves_focus_there` |
| Measuring the column of a match on a very long line could not be cancelled | Low | Checked every 4,096 graphemes | `column_measurement_stops_when_cancelled` |
| `Searching 1 files…`; missing doc comments; no test for Replace Next on an unopened file's row; no PTY test of Current session in a folder session | Nit, test gap | Fixed; tests added | `scan_progress_uses_the_singular_for_one_file`, `replace_next_on_an_unopened_files_row_replaces_in_its_tab`, PTY `folder_session_search_lists_and_replaces_in_unopened_files` |
| (re-review) The results list never showed unopened files' rows when they arrived while its first page was being prepared: the window's repeated request was dropped as a duplicate (present since stage 06; the new PTY test failed 4 in about 50 loaded runs) | Medium | A page in flight answers a request only if it was started with the same file rows | `a_page_in_flight_does_not_swallow_the_request_for_new_file_rows` (page held by a test gate; `left: 1, right: 4`) |
| (re-review) A Replace All refused after its files opened kept what it expected of them, for a later Replace All to report | Low | Forgotten on refusal and on a failed run | — (by reading) |

**Tests and CI reliability**

Each was reproduced under CPU load (busy loops on every core, or the test
binary pinned to one core beside three busy loops).

| Finding | Fix |
| --- | --- |
| PTY `sessions_new_and_rename_clicks_open_their_forms_at_80x24` clicked while the window was still switching sessions (1 in 8 runs) | Waits for the session button and for `working` to clear; the redundant second switch and a dead Escape branch are gone |
| `expect_status` was satisfied while settings were still starting, when keys other than Escape are dropped (two old search tests) | Not satisfied while the row shows the Use defaults button |
| `click_label_until` waited 30 s for a label that had gone after a late first click, and could not click a button the stale release had left focused as `>Label<` (`mouse_tabs_overflow_and_stale_release`, 3 in 20 runs on one core) | Checks the text first, looks the label up without waiting, and clicks either form |
| PTY `folder_root_loss_preserves_a_dirty_tab` expected the caret position in the status row while the tab's refresh error held it (1 in 20), and clicked **Retry** after polling could have removed it | Checks the caret by the terminal cursor; clicks Retry only if it is on screen |
| `polling_is_bounded_and_off_the_input_thread` asserted a tick took under 250 ms (2 in 8) | Rewritten without a clock (above) |
| The test helper `open_and_switch` could wait for a completion a foreground call already held (1 in 17 full runs) | Settles completions in its loop |
| An unwaited cursor assertion in a search test (1 in 25 on one core) | Polls |
| Two tests forced a write failure with directory permissions, which a privileged user ignores | Both inject the failure; they pass as root and unprivileged |
| Two tree tests relied on directory timestamps finer than some file systems keep | The folder is aged first |
| New unit tests used fixed 10 s and 20 s waits | `crate::test_support::deadline()` |
| PTY `find_match_rows_settings_stepper_controls_both_windows` (from 0.2.x) asserted the Find window's layout on the first screen that showed its last result; a PTY read can end part way through a frame (seen in the macOS job of run 50390705336, and in 1 of 40 loaded local runs as a pane whose corner was not drawn yet) | Waits for a screen on which the whole pane agrees, and prints the screen if none comes |

The retry added for the highlighting worker test (`94330a0`) was reviewed
and judged sound: only an exact timeout reply from a cleanly exiting worker
is retried.

**Re-review of the fixes.** Rows marked *(re-review)* above came from it.

- Rename and delete: correct; one hardening taken (a Save that moves its
  tab asks for a fresh catalog observation, so an observation already in
  flight cannot move it back for one poll).
- Tree: no finding; 40 runs of the panel's unit tests under load without
  a failure, where the old clock assertion failed about once in 20.
- Side panel: correct. The key map was checked against `main`'s as an
  oracle over 150,000 generated configurations: all 73,869 that 0.2.8
  accepts load, with the same dispatch in every 0.2.8 context, and the
  default map is unchanged.
- Session search: sound apart from the paging race, which its new PTY test
  exposed under load.

**README.** `folder` is listed as a workspace key context with its yielding
rule; `.git` entries; the root's Rename and Delete; New on a loop link.

**Not changed.** `decode_panel` accepts `..` in a saved expanded path, which
ede never writes; such a path is never joined to the root and is dropped at
the next listing. The lossy-name length check can refuse a non-UTF-8 name
near 255 bytes that would fit (fixed afterwards; see
[Name and path limits](#name-and-path-limits--2026-12-19)). `.gitignore`
still ignores `.cargo`
anywhere. `macos_ui_findings.md` and `macos_ui_plan.md` stay beside this
file as working notes linked from it.

**Checks** on the fixed revision, Linux x86_64 container (as root), Rust
1.100.0, `ulimit -Sn 256`: `cargo fmt --all -- --check` and `cargo clippy
--workspace --all-targets --locked -- -D warnings` clean; `cargo test
--workspace --locked` passes: 720 unit tests (3 ignored), 145 terminal
tests (13 ignored), and the cli (7), document (41), highlighting (21),
prepared-edit (5) and search (6) suites. Under load: ten runs each of the
unit and terminal binaries beside four busy loops, then six runs of the
terminal binary pinned to one core beside three, without a failure; the
same pass before the last three fixes failed two of eight terminal runs
(the paging race and the alert layout). Not run here: macOS (CI runs it),
and real terminals; the hand checks on Terminal.app and iTerm2 stay
deferred as recorded under Live acceptance.

**CI and version.** With the fixes pushed at `5a01fce` (still
`0.3.0-stage7`), the macOS job of the draft PR passed (run 50388716372).
The Linux-only steps of the workflow were run in the container on the same
revision, without the 256 MiB memory limit it cannot apply: the tmux and
X11 integration tests, the release highlighting suite and heap-ceiling
test, and the large highlighting-with-search, recovery-and-refresh,
search-and-replace and interactive benchmarks (ordinary corpus) pass. The
version was then finalized: `Cargo.toml` and the `ede` entry in
`Cargo.lock` read `0.3.0`, `main` is still at `0.2.8`, and `ede --version`
reports `ede 0.3.0`. The PR left draft after that, which starts the Ubuntu
job beside the macOS one. On the finalized commit `ef502af` the Ubuntu job
passed every step, the memory-limited benchmarks included (run
50390705336), and the macOS job passed in the push's own run (50390705519)
but failed in the other on the old Find match rows PTY test, whose race is
fixed in the table above. Results for later commits are on the PR.

### Name and path limits — 2026-12-19

At the human's request, in this PR at `0.3.0`: see Decisions, *The file
system judges length*. Written test-first; each test below failed before
the change (`cf21d4b`, unless another revision is named) for the reason
given.

| Check | Before the change |
| --- | --- |
| `app::folder::name::tests::length_is_left_to_the_file_system` (no length rule; the field still caps at 4,096 bytes) | `Names are limited to 255 bytes.` |
| `app::folder::tests::a_lossy_name_longer_as_text_than_on_disk_renames` (Linux: 104 bytes on disk shown as 304; Enter unchanged sends nothing, an edit keeps the original bytes) | refused with the 255-byte message |
| `entries::tests::a_too_long_refusal_names_the_limit_it_ran_into` (classification from `pathconf` results, boundaries, unknown limits, a folder too long to look up) | *new* |
| `entries::tests::a_name_the_file_system_finds_too_long_is_refused_inline` (`NAME_MAX` accepted, one more refused: file, folder, rename; nothing changes) | `File name too long (os error 36)` |
| `entries::tests::multi_byte_names_reach_the_limit_in_bytes_on_linux` | same |
| `entries::tests::a_path_the_file_system_finds_too_long_is_refused_inline` (one byte over `PATH_MAX` refused, the boundary renames) | same |
| `entries::tests::a_folder_past_the_path_limit_is_reported_as_a_long_path` (folder made through handles) | `File name too long (os error 36)` |
| `entries::tests::renaming_an_entry_past_the_path_limit_is_a_long_path` (review finding) | `Name or path too long.` at `6110ab6` |
| PTY `folder_panel_leaves_name_length_to_the_file_system` (a 303-byte name shows `Name too long.` under the field; Linux: a lossy name renames) | the 255-byte message; the lossy rename never reached the disk |

**Mutations.** Fifteen deliberate breaks, each in an isolated run: the
boundary comparisons, each classification arm, both `ENAMETOOLONG` lookup
arms, the `reason` branch, the folder passed for a create and for a
rename, the measured path, the order of the two limits, the lossy
unchanged-name check, the splice, and restoring a 255-byte rule. Each
fails a test named above, except a negative limit cast to `usize`, which
is equivalent (never exceeded, like an unknown limit).

**Review.** An independent reviewer followed `REVIEW.md` on
`cf21d4b..6110ab6`. Findings: the macOS boundary failure below (High,
test only); a rename of an entry whose own path is too long was reported
as `Name or path too long.` (Low, fixed: the longer of the old and new
paths is measured); this record and its link were missing (Low, added);
a doc comment claimed the messages fit the narrowest panel (Nit: they fit
the default width); "U+FFFD for each invalid byte" is one per invalid
sequence (Nit, reworded). Nothing else in create, rename, the catalog's
path limits or the hard-link fallback is affected.

**CI.** The macOS job twice failed the long-path test for reasons of the
test: its fixture could leave a final name over 255 bytes under macOS's
1,024-byte `PATH_MAX` (`6110ab6`), and macOS counts a path after
following `/var -> private/var`, so the boundary rename of the temporary
folder was refused 8 bytes early (`7f84581`; the fixture is built on the
canonical folder). In that case ede rightly says `Name or path too
long.`.

**Checks** on Linux x86_64 (container, root), Rust 1.100.0, `ulimit -Sn
256`: `cargo fmt --all -- --check` and `cargo clippy --workspace
--all-targets --locked -- -D warnings` clean; `cargo test --workspace
--locked` passes (728 unit tests, 3 ignored; 146 terminal tests, 13
ignored; the other suites unchanged). Under four busy loops, fifteen runs
of the new PTY test with the stage 03 rename test, and twenty of the new
unit tests, without a failure; the deep temporary folders are removed.
Not verified: file systems other than ext4 and APFS, and the hand checks
on Terminal.app and iTerm2, which stay deferred.

### `.gitignore` — 2026-12-19

The `.rustup`, `.cargo` and `.bash_history` entries added in this stage
matched those names at any depth, so a project's own `.cargo/config.toml`
would have been ignored without notice. At the human's request they stay,
anchored to the repository root: `/.rustup/`, `/.bash_history`, and
`/.cargo/*` with `!/.cargo/config.toml`. Checked with `git check-ignore
--no-index`: a root `.rustup/…`, `.bash_history` and `.cargo/registry`,
`git`, `bin` and `env` are ignored; `.cargo/config.toml` and the same
names in a subfolder are not. No application code changed.

### Coverage review — 2026-12-20

At the human's request, in this PR at `0.3.0`: see Decisions, *Coverage
review*. `cargo llvm-cov --workspace` on `0e3f306` measured 91.5% of lines
and 92.7% of functions. Six reviewers, each following `REVIEW.md`, read the
uncovered code and ran about 90 single-line mutations against the full
suites; a mutation that every test let through marked a gap. They found
seven defects (D1–D7) and the gaps listed below. Implementers fixed each
defect test-first and wrote the missing tests; four further rounds of
independent review followed, each fixed and checked again.

**Defects.** Each test failed before its fix for the reason given.

| Defect | Tests | Before the fix |
| --- | --- | --- |
| D1 unchanged Rename trimmed `notes ` to `notes` | `app::folder::tests::unchanged_name_with_surrounding_spaces_renames_nothing`, and the lossy-name case | the file was renamed |
| D2 worker exit 73 reported as a generic failure | `syntax::worker::tests::worker_failures_are_classified`; a live worker's bad reply does not wait | 1–4 in 300 runs misclassified |
| D3 overlong CSI typed its tail | `ingress::tests::overlong_csi_is_dropped_without_typing`, discard ended by DEL, text or quiet input | the tail reached the document |
| D4 crashed catalog stages kept | `recovery::catalog::tests::crashed_catalog_stages_are_removed_on_open`, a process killed during a checkpoint, the sweep continues after a failed removal, stages and instances whose owner cannot be checked are kept | `a crashed catalog stage survived opening` |
| D5 stalled OSC 52 copy exited 1 | PTY `a_stalled_terminal_copy_is_cancelled_and_editing_continues` and `a_stalled_terminal_copy_still_honours_termination_signals`; `terminal::tests` for admission, stall, total limit, cancel, pacing and signals | `the stalled copy ended the editor` |
| D6 Backspace removed a code point | `app` tests for Go To, Open URL and Session Name; `settings_ui::tests::backspace_deletes_a_whole_grapheme_in_a_settings_field`; `tail_cells` and `fit_cells` | `"ae"` left for `"a"` |
| D7 messages | the unusable profile root (PTY), `future_or_torn_catalog_is_refused_and_retained`, the startup attach and file monitor, Go To | `ede: Not a directory (os error 20)` |

Found while testing and fixed the same way:

- N1: a 0×0 terminal with piped stdin stopped ede (`0x0 ended the editor (piped: true)`).
- N2: piped input that ended below 40×8 stayed blank (`a_capture_ending_at_zero_rows_shows_its_text_after_the_resize`).
- A caret reveal requested with no rows pinned the caret's line to the top: `edits_without_rows_reveal_the_caret_once_the_window_is_drawable`, and `a_deferred_reveal_survives_a_cancelled_or_failed_layout`.
- N5: input ignored while a tab opened was not reported (`input_while_opening_is_reported_until_the_tab_is_ready`, `ignored_input_keeps_the_clipboard_outcome_on_every_path`).
- Exit left an empty `ede-*` folder in `TMPDIR` after following a file. The PTY test quits 8 times by Ctrl+Q and SIGTERM; 5 of 5 runs failed before the fix. The `stream::Threads` tests cover the wait, which ends as soon as the last capture thread does.
- A sweep error arm, the Save and Save As free-space checks, and the macOS pasteboard's regular-file check (a socket was accepted) also gained tests.

**Gaps closed.** Tests now cover input for a tab just left, a Cut whose
desktop write failed, edits after a conflict's Save Copy, Quit with an
unresolved scratch conflict, newer and torn catalogs, a peer's checkpoint
before the first keystroke, checkpoint failure and acknowledgement, peer
updates behind queued keys, the startup sweep and live peers, bitmap
eviction and compaction, input behind a quit guard, keys to a dialog hidden
by a tiny window, field pastes for a closed field, Replace Next's stale
selection, shared-scratch Discard, Close and Quit during export, the undo
budget, refresh alignment and admission, copytruncate and the follow seam,
cross-device symlink and special-mode saves, Go To, the folder panel's
Delete, New Folder, hidden files, loops and broken links, folder search
details, cancel and quit, abnormal termination and relaunch, startup
errors, the tmux and X11 clipboard routes, settings files and services, and
library entry points. Each implementer's notes record the mutation that
each test kills; the few that survive are equivalent or have no seam
(a non-root foreign owner, a post-kill `wait` arm, the 15 s X11 idle
timeout, and one drop-order mutation in the capture thread).

**Test harness and CI.** PTY tests hold keys while settings are still
starting (ede drops them by design): with settings slowed by 700 ms, 22
tests failed before and none after. `expect_ready`, `reply`, `barrier`,
`expect_selected_row` and full-screen checks replace fixed sleeps. Dropping
a test process ends its whole process group, and failures save the
terminal transcript. `folder_panel_explains_loops_and_broken_links` failed
about 1 run in 300 under load, because an editor publication replaced the
panel's notice before it was drawn; the test now waits for each state, and
passed 2,400 runs under load without a failure. CI adds a coverage job, a
macOS pasteboard step, a `tmux` job on macOS that gates the build, the
memory-limited resource measurement, and transcript uploads with
`upload-artifact` pinned by commit.

**Accepted limitations.** (a) A source blocked in I/O at exit, such as a
stalled download, can still leave its working folder; exit waits 200 ms
for it, which leaves the storage shutdown about 50 ms of the 250 ms exit
bound. No edit is lost, because checkpoints are crash-safe. (b) A terminal
that ignores CAN inside a clipboard sequence may apply a partial copy when
ST ends it. (c) An editor publication replaces a window's own notice, such
as a folder panel message, so a notice can be replaced before it is drawn
while a followed or remote tab updates often.

**Checks** on Linux x86_64 (container, root), Rust 1.100.0, `ulimit -Sn
256`: `cargo fmt --all -- --check` and `cargo clippy --workspace
--all-targets --locked -- -D warnings` clean; `cargo test --workspace
--locked` passes at `d4a10da` (919 unit tests, 3 ignored; 181 terminal
tests, 14 ignored; document 53, highlighting 22, search 8, cli 8,
prepared_edit 5) and leaves no `ede-*` folder in a fresh `TMPDIR`. The
ignored X11 (6) and tmux (7, without the Alt-click test) suites pass.
Under four busy loops: the terminal suite five times in a row and the
unit suite twelve times, without a failure. `cargo llvm-cov --workspace`
now measures 93.7% of lines (4,954 uncovered, from 6,073), 94.6% of
functions and 92.2% of regions (from 89.9%). Not verified here: the
macOS-only changes (the pasteboard check and its test, the harness's
foreground-job and zombie handling, the slave poll), which first run in
macOS CI below, and the hand checks on Terminal.app and iTerm2, which stay
deferred.

**CI.** The first runs of `6e26bd4` on GitHub found two ede defects and
test faults that this container cannot show:

- *ede, macOS.* `ede &` from a job-control shell stopped on SIGTTOU while
  it set raw mode, as intended, but `fg` then ended it with `Interrupted
  system call`: macOS fails the interrupted `tcsetattr` with EINTR where
  Linux restarts it. Terminal attribute calls are now retried when
  interrupted (`terminal::tests::interrupted_mode_changes_are_retried`;
  PTY `a_background_launch_waits_for_fg_and_then_runs` passes on macOS).
- *Tests, macOS.* The last close of a PTY waits for its echo to be read,
  so the drop test reads while its wrapper exits; bash's history expansion
  read `$!` in the job-control shell (`set +H`); a stale release left
  `>Summary<` focused, so that click is repeated; `>Details<` stays drawn
  beside Tab Details, so eight tests waited on it before Escape was
  handled, and in `follow_survives_copytruncate` the next Escape and
  Ctrl+Q then arrived together and were read as Alt+Ctrl+Q. They now wait
  for Tab Details to close.
- *ede, macOS (likely cause).* One run drew no frame after a resize at a
  tiny size: the editor kept drawing at the old size, so its terminal
  reader never saw the new one. That reader blocks in `read` when `poll`
  reports input, and a macOS tty can report readiness with an empty
  queue (the reason the `/dev/tty` path is non-blocking); size checks
  then wait for the next key. It now reads only when `FIONREAD` shows
  bytes or the terminal hung up, and otherwise polls again after 5 ms
  (`ingress::tests::the_reader_reads_only_queued_bytes_or_a_hangup`). This
  could not be reproduced here or confirmed on macOS; the failure has not
  recurred since.
- *Tests, Ubuntu.* A session search started while the opened tab was
  still preparing skipped it as loading and reported itself incomplete;
  `open_last_row` now waits for Ready.
- *Tests, Linux coverage.* The abnormal-exit test killed ede after a
  checkpoint of only the keys read first; it now waits for a published
  checkpoint that holds the whole text. A helper killed while writing its
  coverage profile left a torn file that stopped the merge; the job drops
  unreadable profiles and reports how many (one or none per run so far).

At `7a5641d` every job passes: the check job on ubuntu-latest and
macos-latest (non-root; macOS ran 909 unit and 180 terminal tests, the
pasteboard test and the permission tests that skip as root), the tmux job
on macOS (8 tests), and the coverage job, which measured 94.6% of lines
with the ignored tmux and X11 suites included. Locally, three parallel
copies of the terminal suite under four busy loops passed 24 runs.
