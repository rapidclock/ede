# ede 0.3.0 folders — macOS UI test plan

Use the [stage 7 acceptance IDs](07_integrated_live_acceptance.md) on one
candidate SHA per run. See [local findings](macos_ui_findings.md) for the
tested revision, partial coverage and open rechecks.

## Run setup

Run every case at 80×24 in both Terminal.app and iTerm2 with mouse reporting
enabled. Repeat A2, A4a, A5a and A9 at 40×8 and full screen. Check dark and
light profiles for the tree, menus, errors, status, focus and destructive
actions. Repeat A6a under tmux. Record any intercepted key as blocked and
try the alternate input separately. Use physical mouse and keyboard input.

From the repository root, run this in a fresh shell for each independent
run. Use only the disposable paths below. Delete is permanent. Recreate
fixtures before destructive repeats. Use a normal user on APFS.

```sh
git rev-parse HEAD
cargo build --locked
ede_bin="$PWD/target/debug/ede"
"$ede_bin" --version
lab=$(mktemp -d /private/tmp/ede-ui.XXXXXX) || exit 1
export EDE_STATE_DIR="$lab/state" XDG_CONFIG_HOME="$lab/config"
p="$lab/src"
mkdir -p "$p/docs/sub" "$p/.git" "$p/empty" "$p/locked" "$lab/out" "$lab/other/src"
for f in README.md docs/a.txt docs/sub/b.txt .hidden .git/skip; do
  printf 'needle\n' > "$p/$f"
done
printf 'outside\n' > "$lab/out/file"
printf 'keep\n' > "$p/locked/item"
chmod 555 "$p/locked"
printf '\000needle' > "$p/binary"
printf '\377needle' > "$p/invalid"
ln -s README.md "$p/one"
ln -s one "$p/two"
ln -s two "$p/three"
ln -s three "$p/four"
ln -s absent "$p/broken"
ln -s docs "$p/inside"
ln -s ../out "$p/outside"
ln -s . "$p/docs/self"
ln -s .. "$p/docs/up"
printf 'Lab %s\nBinary %s\n' "$lab" "$ede_bin"
"$ede_bin" "$p"
```

For a second window set lab and ede_bin to the two printed paths, then
repeat the export and p assignments. Launch without arguments for restore.
For exact search counts use a fresh run and the separate corpus below.

## A1 — Opening and identity · [#47](https://github.com/rapidclock/ede/pull/47)

- **A1a** Verify the initial src label and path in Sessions. Open the same
  folder again through Ctrl+O → Open Folder using F6 and Enter. Expect
  src (2). Open other/src with the mouse. Expect src (3). Rename a session
  and close one duplicate. Verify the directory and other sessions survive.
- **A1b** In Open, Enter and double-click descend into a folder. Open Folder
  uses a highlighted directory, typed directory, or current directory for
  a file selection or empty list. Check compact labels and focus. Save,
  Export, Follow and remote save should omit Open Folder.
- **A1c** Run the binary with a directory plus file, two directories, piped
  input plus directory, and `--follow "$p"` from a terminal. Each should
  exit 2 with a usage message and leave Sessions unchanged.

## A2–A3 — Panel and navigation · [#48](https://github.com/rapidclock/ede/pull/48)

- **A2** Start fresh at 80 columns. Expect a 20-column panel. Drag both ways
  and use Alt+Left/Right with panel focus for two-column steps. Minimum 12,
  document retains at least half. Shrink until fewer than 20 document
  columns would remain. Panel hides and returns on widening. Test ‹, ›,
  Ctrl+B, Ctrl+E and Escape. Check typing goes to the focused area.
- **A3a** Check folders first, case-insensitive sort, yellow > and v, cyan
  folder names, magenta file marks, two-space nesting and ellipsis for long
  names. Click to select, click arrow or double-click to toggle. Exercise
  arrows, Enter, Home/End, paging and wheel. Left stops at root. Double-click
  and Enter on the same file should reuse its tab and highlight the row.
  Toggle both initially enabled Folder Options independently.
- **A3b** In the second shell run the following. Expand big and check 5,000
  entries plus 200 omitted. Scroll to both ends. Expand many directories
  under many and keep typing in a scratch during refresh. Check for lost keys.

```sh
mkdir "$p/big" "$p/many"
jot 5200 | while read -r i; do printf 'bulk\n' > "$p/big/$i"; done
jot 200 | while read -r i; do mkdir "$p/many/$i"; done
```

## A4 — Create and rename · [#49](https://github.com/rapidclock/ede/pull/49)

- **A4a** Repeat [F1](macos_ui_findings.md) in a separate folder with only
  README.md. Check stem selection, menu below selection and focused new tab.
  Right-click a folder, file and blank tree area. Expect menu at pointer
  and creation inside, beside and at root respectively. Right-click the
  document and expect no tree menu. Repeat with +File, +Dir and Ren.
  A new folder should be selected and expanded.
- **A4b** Try empty, dot, double dot, a slash, 256 ASCII bytes and an existing
  name. Expect inline errors and unchanged disk contents. Escape cancels.
  Check a valid Unicode name and case-only rename on case-insensitive APFS.
- **A4c** Open docs/a.txt directly and through inside in separate windows.
  Keep edits unsaved. Rename docs, check both tabs follow the intended file
  and verify Save at the new path. Repeat via /tmp and /private/tmp. Rename
  only a link and verify direct tabs stay put. During a pending save expect
  rename to wait or be refused. Record blocked if timing cannot be observed.

## A5 — Permanent delete · [#50](https://github.com/rapidclock/ede/pull/50)

- **A5a** Use Delete, Del and menu on a file and a folder. Verify Cancel
  focused. Try Escape, Cancel and outside click separately. Check disk after
  each. On big expect counting before Delete becomes available and a total
  of 5,200 files. Confirm once and verify progress and removal.
- **A5b** Dirty docs/a.txt in a second window. Delete docs. Check counts and
  a second prompt identifying unsaved tabs. Cancel there and verify edits
  and files. Repeat with Delete Anyway. Tabs retain edits and report missing
  files. Save conflicts, Save As outside succeeds. Check root cannot be deleted.
- **A5c** Delete outside and verify out/file survives. Delete locked and
  verify the error names the failed entry and removal count agrees with disk.
  Restore fixture permissions afterward with `chmod 755 "$p/locked"`.
  Replace a selected file externally while confirmation is open. Verify the
  replacement survives confirmation.

## A6 — Links and external changes · [#51](https://github.com/rapidclock/ede/pull/51)

- **A6a** Check italic names and dim arrows, with arrows still legible without
  italics. Open three, check both paths in Tab Details and save through it.
  Verify links survive. Four and broken should explain failure. Self and up
  show loop and refuse expansion. Inside and outside expand one level per
  action. Start creation under outside. Actual destination warning must stay
  visible while typing. Cancel.
- **A6b** Create, rename and remove a disposable file externally in expanded
  docs. Allow several seconds for updates. Selection stays or moves to a
  surviving neighbor. Repeat collapsed, reopen and use Refresh. With dirty
  text run `mv "$p" "$lab/away"`. Expect Folder not found and Retry with
  editing intact. Run `mv "$lab/away" "$p"`, retry and check expansions.

## A7–A8 — Persistence and close · [#46](https://github.com/rapidclock/ede/pull/46)

- **A7** Create two scratches. Save As starts at src. Save one under out,
  keep the other unsaved. Verify the external tab stays outside the tree.
  Expand docs, change options, resize and collapse. Quit and relaunch without
  arguments. Verify tab order, active tab, scratch text, options, collapse,
  restored width and expansions.
- **A8** Quit with a separate ordinary session available. Move src away as
  in A6b. Relaunch and inspect Sessions for the error and disabled Switch.
  Restore src and verify access returns. Repeat missing with two scratches
  per trial. Try Cancel, Save Individually with cancellation after one save,
  Move All to default, and Discard All with second confirmation. Verify the
  remaining scratches or destination each time. After successful close,
  restore and reopen the directory. Expect fresh state.

## A9 — Find and Replace · [#52](https://github.com/rapidclock/ede/pull/52)

Create this separate corpus and open search as a folder session.

```sh
s="$lab/search"
mkdir -p "$s/sub" "$s/.git" "$lab/cap"
for f in a sub/b .hidden .git/skip; do printf 'needle\n' > "$s/$f"; done
cp "$p/binary" "$p/invalid" "$s/"
jot 70 | while read -r i; do printf 'capacity\n' > "$lab/cap/$i"; done
```

- **A9a** Before opening a tab repeat [F2](macos_ui_findings.md). Open a,
  append a second needle without saving, add one needle in a scratch and
  one in an outside tab. Ctrl+F, Current session should yield six matches
  across three tabs and two unopened files. Tabs precede relative paths.
  Hide dotfiles and rerun for five. Open .hidden then hide again for six.
  Summary should explain binary and invalid UTF-8 skips. Check Current tab
  isolates one tab and an ordinary session searches only its open tabs.
- **A9b** Select an unopened result and verify caret placement. Repeat after
  externally editing the matched line. Expect a changed-file warning.
  Search bulk in src with big present. Check progress, populated result
  pages as counts grow, responsive typing and Escape retaining partial hits.
- **A9c** Fresh search session, hidden visible, only a open and clean. Ctrl+H,
  replace needle with thread across Current session. Expect three matches
  in one tab and two unopened files. Cancel first. Confirm on retry. Verify
  three dirty tabs, unchanged disk and one Undo per tab. Before undoing, search for thread and verify three fresh matches.
  In cap create a separate file with a unique word, replace that word, then
  search for capacity in the same window. Expect 70 file rows without stale
  Replaced labels. Try saving into locked, scroll the error to End, dismiss it and retry Replace All.
  The next confirmation starts at the top and Home returns there.
- **A9d** Fresh cap session, no open tabs. Replace All on capacity across
  70 files must report insufficient space for the 64-tab limit. Verify zero
  new tabs and no disk changes. Repeat with a dirty matching tab and verify
  its text and undo history are unchanged.

## Sign-off

Record one row per case and environment. Attach screen captures, key sequence,
disk evidence and reproduction frequency for failures. Repeat failures with
fresh state. Keep blocked cases open until run in the intended terminal.
Require all applicable cases to pass or record explicit release deferrals.
Run `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`
and `cargo test --locked` at the same SHA. Record ignored tests separately.

| Case | SHA / version | macOS / terminal | Size / theme | Input | Result | Evidence / issue |
| --- | --- | --- | --- | --- | --- | --- |
| A1a | 969f4e8 / 0.3.0-stage7.dev.6 | 27.2.1 / Chrome→ttyd→tmux | 80×24 / dark | Chrome mouse+keys | Pass | findings A1a, F4 |
| A1b | 8e72c78 / dev.13 | tmux 80×24 | 80×24 / dark | injected keys | Pass | Enter on docs/ descended; Save As showed no Open Folder; unit `only_the_open_picker_offers_open_folder` covers Save, Export, Follow and remote Save at 80×24 and 40×8 |
| A1c | 8e72c78 / dev.13 | tmux 80×24 shell (TTY stdin) | — | shell | Pass | `--follow DIR` printed `ede: a folder cannot be opened with piped input or --follow`, exit 2, no state dir created |
| A2 | 969f4e8 | Chrome→ttyd→tmux | 80×24, 40×8, 252×57 / dark | Chrome + injected Alt | Pass | |
| A3a | 969f4e8 | Chrome→ttyd→tmux | 80×24 / dark | Chrome | Pass | |
| A3b | 969f4e8 | Chrome→ttyd→tmux | 80×24 / dark | Chrome | Pass | |
| A4a | 8e72c78 / dev.13 | Chrome→ttyd→tmux | 80×24, 40×8 / dark | Chrome | Pass | F1 fixed dev.9, retested dev.10 |
| A4b | 969f4e8 | Chrome→ttyd→tmux | 80×24 / dark | Chrome | Pass | |
| A4c | 969f4e8; tests at dev.14 | Chrome→ttyd→tmux, two processes; unit tests | 80×24 / dark | Chrome + injected; save gates | Pass (tests for pending save) | Live: retarget, peer Save, alias and link cases pass. Pending save cannot be timed live; covered by gated-save tests in `entries.rs`, each guard mutation-checked |
| A5a | 969f4e8 | Chrome→ttyd→tmux | 80×24, 40×8 / dark | Chrome | Pass | progress too fast to observe |
| A5b | 969f4e8 | Chrome→ttyd→tmux, two processes | 80×24 / dark | Chrome | Pass | |
| A5c | 969f4e8 | Chrome→ttyd→tmux | 80×24 / dark | Chrome | Pass | |
| A6a | 969f4e8 | Chrome→ttyd→tmux | 80×24 / dark | Chrome | Pass | non-italic fallback needs native |
| A6b | 8e72c78 / dev.13 | Chrome→ttyd→tmux | 80×24 / dark | Chrome | Pass | F7 fixed dev.8, retested dev.10 |
| A7 | 8e72c78 / dev.13 | Chrome→ttyd | 80×24 / dark | Chrome | Pass | F6 fixed dev.10, retested dev.10 |
| A8 | 969f4e8 | Chrome→ttyd | 80×24 / dark | Chrome | Pass | |
| A9a | 8e72c78 / dev.13 | Chrome→ttyd→tmux | 80×24, 40×8 / dark | Chrome + injected | Pass | F2, F5 fixed dev.8, retested dev.10 |
| A9b | 969f4e8 | Chrome→ttyd→tmux | 80×24 / dark | Chrome + injected Escape | Pass | |
| A9c | 8e72c78 / dev.13 | Chrome→ttyd→tmux | 80×24, 40×8 / dark | Chrome + injected | Pass | F8 fixed dev.7/dev.11, F10 fixed and retested dev.13 |
| A9d | 8e72c78 / dev.13 | Chrome→ttyd→tmux | 80×24, 40×8 / dark | Chrome | Pass | F3 fixed dev.8, retested dev.10 |
| Light | 969f4e8 | Chrome→ttyd→tmux | 80×24 / light | Chrome | Partial (F9) | native light profiles pending |
| Native | — | Terminal.app, iTerm2 | — | physical | Deferred | later phase |
