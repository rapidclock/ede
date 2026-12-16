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
  `clipboard_settings_validate_save_and_reload` (issue #38) is reported, not
  skipped.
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
set -eu
ROOT=${1:-/tmp/ede-accept}
rm -rf "$ROOT"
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
  merge into `main` (overview, AGENTS.md).
- **Rename through another path** (review finding). Rename now moves every
  tab whose path reaches the renamed entry under another spelling, as Delete
  already matched them: a symlinked folder, a `..` component, or `/tmp` and
  `/private/tmp`. Before the rename, the window and the catalog collect each
  spelling in use (`Renamed::prefix` in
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

### Live acceptance

Pending: macOS Terminal (run by the human) and Ubuntu 26.10 Ptyxis in UTM
(run by a local session).
