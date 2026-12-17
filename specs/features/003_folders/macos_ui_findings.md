# macOS UI findings for ede 0.3.0-stage7.dev.6

Tested `claude/project-thread-020tyb` at `969f4e8` on macOS 27.2.1
(26B131), arm64, Rust 1.100.0. Case IDs refer to the [local test plan](macos_ui_plan.md).
The rechecks used a macOS pseudo-terminal and tmux with injected input.
Physical input and light and dark profiles in Terminal.app and iTerm2
still need verification.

`cargo test --locked --test terminal -- --test-threads=1` finished with
136 passed, 1 failed (F1) and 13 ignored.

## F1 — Shift+F10 after rename times out in the terminal test (A4a)

Run `cargo test --locked --test terminal folder_panel_renames_and_creates_entries -- --exact`.

With only `README.md` in the folder, press Ctrl+E, End, Ctrl+R, type
`NOTES` and press Enter. The test sees the renamed row, verifies the rename
on disk and sends Shift+F10 (`ESC [21;2~`). It expects the New File and
New Folder menu before creating `todo.txt`.

Both the suite and isolated run timed out at `tests/terminal.rs:2862`
with `missing "New Folder"`. Neither reached creation. In an 80×24 tmux
pane, sending the same sequence after the working indicator cleared
opened the menu. The cause remains open. Compare immediate and delayed
keypresses on a physical keyboard.

## F2 — New Scratch obscures Find & Replace at 40×8 (A9a)

Open a folder containing `docs/` and `README.md` with no tabs. At 40×8,
press Ctrl+B twice, Ctrl+E, Enter, then Ctrl+H. The empty-session prompt
covers the title and header controls. With a scratch tab open, the same
form renders correctly at the same size.

```text
┌ Find & ReplacNew Scratch (Ctrl+N) [×]┐
┌ Find & Replace ──────[↑]─[↓]─[−]  [×]┐
```

## F3 — Replace All cuts off the capacity error at 80×24 (A9d)

Open the plan’s 70-file `cap` folder with no tabs. Press Ctrl+H, find
`capacity`, replace with `changed`, expand Options and choose Current
session. Confirm Replace All for 70 unopened files. The footer should
explain the tab limit in full. It stops midword.

```text
└ Replace All would open 70 files, more than the 64 free t┘
```

The refusal worked. The header still showed `No open tabs` and all 70
checksums matched. The dirty-tab and undo checks remain pending.

## F4 — Sessions button clicks need a native recheck (A1a)

An earlier Terminal.app automation run at 80×24 reported that clicking
New or Rename under Menu → Sessions dismissed the dialog. Keyboard
activation opened the rename form. In an 80×24 tmux pane on the same
build, injected clicks on both buttons opened the expected forms.
Repeat with a physical mouse on a non-default session before classifying
this as a defect.

## Partial Terminal.app coverage

The earlier 80×24 run recorded distinct labels for repeated folder opens,
keyboard rename, closing a duplicate without deleting the folder, and
opening highlighted, typed and current directories. All four invalid A1c
invocations reportedly exited 2 with the catalog unchanged. These results
cover only part of the [acceptance matrix](07_integrated_live_acceptance.md).

## Chrome via ttyd on 969f4e8

Chrome Codex browser input, ttyd 1.7.7, `TERM=xterm-256color`, default
dark terminal colors. The browser viewport changed during testing. This
pass used the available large viewport, with no fixed terminal grid.

To recreate the fixture and launch the browser terminal from the repo root:

```sh
cargo build --locked
lab=$(mktemp -d /private/tmp/ede-ttyd.XXXXXX)
mkdir -p "$lab/src/docs"
printf 'needle\n' > "$lab/src/README.md"
printf 'needle\n' > "$lab/src/docs/a.txt"
ttyd -i 127.0.0.1 -p 0 -W -O -o -t enableReconnect=false \
  env EDE_STATE_DIR="$lab/state" XDG_CONFIG_HOME="$lab/config" \
  "$PWD/target/debug/ede" "$lab/src"
```

Open the loopback URL with the port printed by ttyd.

- **A1a / F4** With the non-default `src` session active, click the header
  Menu, click the Sessions category, then click the Sessions action in
  the right column. Click Rename. The Rename session form opened with
  `src` prefilled. Cancel, reopen through the same menu, and click New.
  The New session form opened with an empty Name field. Both clicks
  passed. If repeating after a viewport resize, use the current button
  centers. The modal and header controls moved when the Chrome viewport
  resized. The earlier Terminal.app report remains unconfirmed.
- **A2–A3, partial** Click the disclosure marker beside `docs` to show
  `a.txt`. Double-click `a.txt` and verify an active tab with the body
  `needle`. Click the panel collapse control and then the left-edge
  reopen marker. The tab stayed open and `docs` stayed expanded.
- **A4a, partial** Right-click the open file's tree row. The menu appeared
  at the pointer with New File, New Folder, Rename, Delete and Refresh.
  Escape dismissed it. This check used no rename and does not exercise F1.

The remaining browser cases and the fixed-size and native passes are pending.

### F1 browser reproduction

On the same revision and Chrome/ttyd setup, start with `docs/a.txt` and
`README.md` and no open tabs. Click README.md, click Ren, and verify only
the stem is selected. Type `notes`, then send Enter and Shift+F10
consecutively with no intentional delay. In one run the row changed to
`notes.md` and the menu did not open. A second Shift+F10 after the rename
settled opened the menu below that row. Click New File, type `todo.txt`,
and press Enter. The new tab was focused. On disk, README.md was absent,
notes.md retained its seven bytes, and todo.txt existed with zero bytes.
The browser run used the large dark viewport.

### Additional checks on 969f4e8

- **A1c, non-TTY CLI** With an existing disposable directory and file,
  invoked ede with directory plus file, two directories, piped stdin plus
  directory, and `--follow DIR`. Each exited 2 with a usage error and the
  fresh EDE_STATE_DIR was still absent. The terminal-input variant of
  `--follow DIR` remains separate from this run.
- **A3b, partial, tmux 80×24** Created a fresh folder with `big/1`
  through `big/5200`. Ctrl+E and Enter expanded big and displayed the first
  entries. End moved to the last page and showed 200 omitted. Concurrent
  typing during refresh of `many` is still pending.
- **Automated checks** `cargo fmt --check` and
  `cargo clippy --locked --all-targets -- -D warnings` passed. The terminal
  suite within `cargo test --locked` returned 136 passed, 1 failed and 13
  ignored. The failure was F1 at the same assertion. Cargo exited 101.

### Fixed terminal grid through Chrome, ttyd and tmux

On `969f4e8`, used the Chrome fixture above with ttyd launching
`tmux -S "$lab/socket" attach-session`. Start ede in a private tmux session
with `new-session -d -x 40 -y 8`, set `window-size manual`, disable the
tmux prefix with `set-option prefix None`, and enable mouse forwarding
with `set-option mouse on`. Use `resize-window -x 40 -y 8` or
`resize-window -x 80 -y 24` and verify with
`display-message -p '#{pane_width}x#{pane_height}'`. Chrome's viewport
was larger than the fixed tmux pane.

- **A2, partial** At 80×24 the divider followed the 20-column panel. At
  40×8 it followed a 12-column panel. At 30×8 ede showed its minimum-size
  screen and the panel returned on widening to 80×24.
- **A4a, partial, Chrome input at 40×8** Right-click README.md and click
  Rename. Only README was selected. Enter `notes` and wait for the row
  to settle. Shift+F10 opened the menu above the bottom row, keeping all
  five actions visible. Choose New File and enter `new.txt`. The new tab
  was active. Disk confirmed the original name was gone, notes.md retained
  seven bytes, and new.txt had zero bytes.
- **A5a, partial, 40×8** With README.md present, right-click its row in
  Chrome and select Delete. The confirmation named README.md and highlighted
  Cancel. Click Cancel. A separate injected Delete/Escape check preserved
  README.md on disk.
- **A9a / F2, 40×8** Inject Ctrl+H directly into the tmux pane for the
  empty folder session. The title again read
  `┌ Find & ReplacNew Scratch (Ctrl+N) [×]┐`. With README.md open, the
  compact title and controls were readable in Chrome.
- **A2, additional, Chrome input at 80×24** Drag the divider from the
  default 20 columns toward the right edge, then toward the left edge.
  The document retained at least half the terminal width and the panel
  stopped at 12 columns. Keyboard sizing still needs a focused recheck.
- **A4b, Chrome input at 80×24** Use +File with docs selected (with an
  existing file named `a` in docs). Submit empty, `.`, `..`, `/`,
  `a`, and 256 ASCII x characters. Each submission kept the inline
  editor open with an error. At 12 columns the empty-name message was
  truncated to `Enter a nam…`. At a wider panel the messages identified
  the dot names, slash, existing name and 255-byte limit. Escape
  canceled. Create `café.txt`, select its row, click Ren, replace the
  stem with `Café` and submit. The row and open tab updated to
  `Café.txt` and the directory listing retained `a` and `Café.txt`.
- **A5a, additional, Chrome input at 80×24** With clean `Café.txt`
  selected and open, click Del. The confirmation named Café.txt and
  focused Cancel. Explicit Cancel dismissed it. On a fresh prompt,
  confirm Delete. The status showed `Deleted Café.txt.` and the file
  was absent on disk. The clean tab was still visible immediately after
  deletion. Outside-click behavior needs a controlled recheck.
- **A6b, partial, Chrome view at 80×24** With docs expanded, create
  docs/refresh.txt in a separate shell, rename it to docs/renamed.txt,
  then move it outside the root. The tree added, renamed and removed the
  row automatically. Edit new.txt without saving, then move src to
  its sibling away. The UI showed Folder not found and Retry, with
  the dirty tab and its text still visible. Move away back to src.
  The tree returned automatically with docs expanded and the dirty
  edit intact. Collapsed refresh and explicit Retry remain untested.
- **A9a–A9b, partial, Chrome input at 80×24** With the panel widened to
  about half the terminal, open Menu → Search → Find. Expand Options and
  click Current tab to switch to Current session. Search for `needle`
  while neither docs/a nor notes.md is open. Two results appeared at
  1:1. Click the docs/a result and press Enter. It opened a tab with
  `needle` and the status reported Ln 1, Col 1. The footer before
  opening read `No matches; 2 matches in 2 unopened f…` despite both
  results being visible. The conflicting wording and clipping are
  visible with the wide panel and should be rechecked independently.

## F5 — Find footer starts with “No matches” when unopened files match (A9a)

Observed once at 80×24 in Chrome via ttyd/tmux on `969f4e8` with the
panel widened to about half the grid. Use a folder containing docs/a
and notes.md with one `needle` each, and an open tab with text that
does not match. Leave the two matching files unopened. Open Find via
Menu → Search → Find, expand Options, switch to Current session, enter
`needle` and click Find.

The results list showed both files at 1:1. The footer showed
`No matches; 2 matches in 2 unopened f…`. Expected wording that states
there are matches and distinguishes open tabs from unopened files.
The first result opened docs/a at line 1, column 1. For investigation,
start with the open-tab status text at `src/editor/search.rs:1025`
and how it is combined with the unopened-file result count. Also
recheck with the default panel width to distinguish wording from clipping.

### A9d capacity refusal with and without an edited tab

On `969f4e8`, Chrome/ttyd with the fixed tmux pane at 80×24 confirmed
both variants. In the plan's 70-file corpus, search for capacity and
replace with changed in Current session. The first confirmation showed
70 matches in zero tabs and 70 unopened files. Confirming opened no
tabs and reproduced F3. Open file 1, make an unsaved edit that leaves
the literal capacity in its text, and retry. The confirmation showed
70 matches in one tab and 69 unopened files. Confirming left the sole
tab dirty with its pre-confirmation text `capacityx` and indicated
69 files with only 63 free slots. Close Find & Replace and use Menu →
Edit → Undo. It restored the immediately preceding text `cxapacityx`,
the state before deleting the extra x near the start. All 70 disk
files still contained exactly `capacity\n`.
- **A9d / F3 at 40×8** After undo in the 80×24 run, resize the
  fixed pane to 40×8. The one dirty tab contains cxapacityx and
  therefore has no match. Inject Ctrl+H, Down three times, Up,
  Enter, Right, Enter to reach the confirmation for 69 unopened files.
  Click Replace All in Chrome. The only tab and its text stayed
  visible. The footer clipped after `Replace All would open 69 files, more`,
  hiding the entire explanation of the limit.
- **A9c, partial, Chrome at 80×24** Use a, sub/b and .hidden with one
  needle each. Replace needle with thread in Current session. Cancel
  the all-unopened confirmation and verify no tabs opened. Open a,
  retry, and confirm the prompt for three matches in one tab and two
  unopened files. The three tabs became dirty. Search for thread and
  verify three new rows without Replaced labels. Close the search form
  and invoke Menu → Edit → Undo once in each tab. Each reverted to
  needle and cleared its dirty mark. Disk still held needle in all
  three files. The cap-corpus stale-label and scrolled-dialog variants
  remain pending. F5 also reproduced with the default 20-column panel,
  with its full footer visible as `No matches; 3 matches in 3 unopened files`.
- **A6a and A5c link deletion, Chrome at 80×24** Use the plan's
  link chains and folder links. Browser rendering showed the link
  names italic and their arrows legible. Expanding docs showed self
  and up as loops. Clicking self's arrow left it unexpanded.
  Double-click four for Too many links and broken for Broken link
  to missing. Open three and click Tabs → Details. It showed the
  opened three path and resolved README.md path. Insert x before
  needle and use Menu → File → Save. Disk contained xneedle in
  README.md and one, two and three were still symlinks.
  Expand inside and outside from their disclosure arrows. Select
  outside, click +Dir and type test. The Creating outside src
  warning named the resolved out directory while typing. Escape
  left no out/test. Right-click outside, choose Delete and confirm
  `Delete link outside? Its target is not touched.` The link was
  gone and out/file retained its original content. The non-italic
  fallback and the other A5c failure cases remain separate.
- **A4c, partial, two ede processes with shared state** Open docs/a.txt
  directly from the folder tree in the first process. Start the second
  with src/inside/a.txt, where inside links to docs. Insert x in the
  first buffer and y in the second without saving. In Chrome rename
  docs to renamed using Ren. Save the direct buffer and verify
  renamed/a.txt contains xneedle. The peer retained yneedle, marked
  the disk conflict after the first save, and Tabs → Details showed
  its new path ending in src/renamed/a.txt. The alternate /tmp path,
  alias-only rename, and pending Save timing variants remain pending.
- **A5b, partial, Chrome with two ede processes** Use the A4c pair
  above, with yneedle still dirty in the peer. Right-click renamed,
  choose Delete, and verify the count is three files and zero folders
  (a.txt and two links). Click Delete to reach Unsaved edits. It
  named a.txt in renamed and focused Cancel. Cancel preserved the
  directory. Repeat and click Delete Anyway. The directory was
  removed and the peer retained yneedle in a dirty missing tab.
  File → Save reported the missing path and offered Save As.
  Save As to the fixture's out/recovered.txt wrote yneedle.
  Root deletion protection remains to be exercised in Chrome.
- **A5a and A5c, Chrome at 80×24** In a fresh root create big
  with 5,200 files, locked/item with its parent mode 555, and race.txt.
  Open Delete on race.txt, move the original outside the root from a
  second shell, and create a replacement at that name. Confirm Delete.
  Verified a different inode before confirmation and the replacement's
  original contents afterward. Delete locked. The error named
  locked/item, reported Permission denied and Nothing was deleted,
  and locked/item was intact. Restored mode 755. Delete big. The
  confirmation showed 5,200 files and zero folders, with Cancel
  focused. After confirming, the status was Deleted big and the
  directory was gone. Counting and deletion progress were too fast
  to see at this browser capture cadence.

## F6 — Scratch Save As starts in the launch directory (A7)

Reproduced twice at 80×24 in Chrome/ttyd on `969f4e8`. From the
repository root, launch ede with a disposable folder argument whose
absolute path is outside the working directory. Verify the folder
session is selected, create a scratch, and press F4. The Path field
and file list start at the repository working directory. Cancel,
type into the scratch and press F4 again. The picker still starts at
the working directory. Expected the active folder root per the
[feature overview](overview.md). An absolute path to out/persist.txt
saved the scratch successfully, and the resulting tab did not appear
in the folder tree.
- **A7 persistence, Chrome at 80×24** Save the first scratch to
  out/persist.txt, create a second with `keep scratch`, expand docs,
  drag the divider from 20 to 27 columns, turn both Folder Options
  off, collapse, and quit. Relaunch ede with no argument and switch
  from default to persist. The saved outside tab was first, the
  scratch second and active, and `keep scratch` was intact. The panel
  was collapsed. Reopening restored the 27-column width and docs
  expansion. Both options were still off. The scratch display label
  was renumbered from Untitled 2 to Untitled 1.
- **A8, partial, Chrome at 80×24** Quit with two scratches in persist,
  move the root away, and relaunch without arguments. Selecting
  persist in Sessions removed Switch. Enter explained Folder not
  found. Close Session listed two scratches. Cancel returned to the
  editor and the session could still be selected. In Save Individually
  save the first scratch outside the root, then Cancel at the second
  picker. The first file held `keep scratch`; the session still showed
  `other scratch`. Switch to default and close persist again. The
  prompt counted one scratch. Move All → default → Move Here closed
  the missing session and default displayed `other scratch`.
- **A8 restoration and discard, Chrome at 80×24** In fresh state
  create two scratches, quit, move the root away, and relaunch.
  After restoring the root, leave and reopen Sessions. The missing
  mark cleared and Switch returned. Move it away again, close the
  session, choose Discard All, and verify the second confirmation
  says two scratches, with named files staying on disk. Confirm.
  Status showed Closed persist. Restore the directory and open it
  again. The new folder session had no tabs and a fresh, collapsed
  docs row. The named fixture file survived.
- **A1a, Chrome at 80×24** From persist, open the picker via Menu →
  File → Open. Type the absolute path to persist in Path. Cycle
  with F6 to Open Folder and press Enter. The new session settled
  with the label persist (2).
- **A1a and A1b, additional, Chrome at 80×24** In the Open picker,
  type the parent other/ and double-click its persist/ entry to
  descend. With the empty list, click Open Folder. The label became
  persist (3). Sessions showed persist and persist (2) pointing to
  the original directory and persist (3) to other/persist. Click
  Rename on the active row and submit other-pers. Select persist (2)
  and Close Session → Confirm. Sessions retained default, persist,
  and other-pers, and the fixture file still existed. The selected
  entry, typed path, and current empty directory were all reachable
  in this sequence. Follow and remote picker variants remain pending.
- **A2 keyboard, injected input at 80×24** Focus the panel of the
  search fixture with Ctrl+E. Send Alt+Right as ESC [1;3C and
  Alt+Left as ESC [1;3D. The divider moved from 20 to 22 columns
  and back to 20. Earlier compact and browser drag results apply.
- **A3, Chrome at 80×24** In guards, directory rows preceded files,
  with .dot, A-first and b-second in order. Expand big with the
  disclosure marker and wheel down inside the panel. End reached
  its tail with 200 omitted, and Home then Left returned to and
  collapsed big. Expand several of the 200 child directories under
  many. Create 35 files under expanded many/1, one every 250 ms,
  from a separate shell while typing abcdefghijklmno into a Chrome
  scratch. The tree refreshed and all 15 characters were visible
  in order. Long row text and the omitted notice were ellipsized
  at the panel edge.
- **A2 and A5a, browser-fitted grid** Set the guard fixture's tmux
  window size policy to largest with a single Chrome client. The
  client reported 252×57, then Chrome reevaluated its viewport.
  Both panel and edited scratch remained visible through the
  resize. Select race.txt and click Del. The centered confirmation
  focused Cancel. Click visibly outside below the dialog. It
  dismissed and the file survived on disk.
- **A9c, 40×8 browser view and confirmation** In a fresh copy of the
  three-file needle corpus, inject the query and scope keys to put
  Replace All on the visible row. The empty-session title overlap
  still occurred, but the action remained clickable. Click Replace
  All, verify three matches in three unopened files, and confirm.
  The active dirty tab displayed thread and the footer reported
  three occurrences processed. The complete per-tab Undo check
  used the 80×24 run above.
- **A9b stale match, Chrome at 80×24** Search Current session for
  needle in unopened source containing `header\nneedle\n`. The
  result showed 2:1. From another shell replace the second line
  with `changed externally`. Select the old result and press
  Enter. The loaded tab showed the revised text at line 2,
  column 1 and the footer said `source changed since the search.
  Search again to update.`
- **A9a exact counts, Chrome at 80×24** In the plan corpus, open a
  and append a second needle without saving. Add needle to a scratch
  and open an outside file with one needle. Current session showed
  six matches. Summary listed four matches in the three tabs first,
  then sub/b and .hidden, with separate binary and non-UTF-8 notices.
  Hide dotfiles and rerun for five. Show them, open .hidden, hide
  them again, and rerun for six. Current tab on a showed exactly
  two. The .git fixture did not add a match.
- **A9d / F3, browser-fitted grid** Reconfirm the 69-unopened
  replacement in the cap pane at the browser-fitted 252×57 grid.
  The refusal left the single dirty tab open and still clipped the
  footer after `63 free ta`. A larger terminal does not avoid F3.
- **A9b large search cancellation, 80×24** Search Current session
  for bulk in a fixture with 5,200 matching files under big. Chrome
  showed live Searching and matches-so-far counters. The first
  Chrome Escape arrived too late to verify cancellation. On retry,
  poll the tmux frame and inject Escape at the first frame showing
  matches so far and Cancel search. The footer reported Folder
  search cancelled and the list preserved 1,023 matches, including
  big/1, big/10 and big/100. The cancellation timing was verified
  with injected Escape.
- **Input anomaly during the bulk-search run** A scratch gained
  `10;rgb:d2d2/d2d2/d2d2` after the first Chrome Escape. This resembles
  a terminal color-query reply. Observed once with Chrome → ttyd
  → tmux after switching the pane between fixed and browser-fitted
  sizes. The exact trigger and whether it occurs without tmux still
  need isolation.

## Chrome via ttyd and tmux, remaining-case pass on 969f4e8

Chrome (Claude in Chrome) → ttyd 1.7.7 → tmux 80×24 fixed pane,
`TERM=xterm-256color`, plan fixture recreated in a fresh lab. Launch
tmux attach with `-u` and a UTF-8 locale. Without it, tmux replaced
`⚙`, `‹`, `→` and `…` with `_`. Set tmux `escape-time` to 10 ms. Frames
were read with `tmux capture-pane`. Input was Chrome keys and clicks
unless marked injected.

Harness limits: Chrome takes Ctrl+R (page reload), so use **Ren**
instead. After a Chrome Escape, the next printable key was sometimes
lost. xterm.js sent `ESC` correctly, and injected Escape always worked.
Treat this as a harness issue until a native run shows otherwise.

- **A1b** Not rerun. Enter to descend and the Open Folder omission in Save,
  Export, Follow and remote save remain pending.
- **A2, done** Ctrl+B collapsed and reopened the panel. Clicking `‹`
  collapsed it and clicking the `›` strip reopened it. Ctrl+E toggles
  focus between document and panel. With the panel focused, `q` and `d`
  did nothing. Text typed with the document focused reached the scratch.
- **A3a, done** Yellow `>`/`v`, cyan folder names, magenta file marks,
  red marks for four and broken. Folders before files with
  case-insensitive order, and two-space nesting. Enter on docs expanded
  it. Enter on self (loop) left it unexpanded. Enter toggled sub both
  ways. Double-clicking docs collapsed it. Enter on a.txt and then a
  double-click on its row left one a.txt tab with the row highlighted.
  PageDown/PageUp moved the selection inside expanded big. Show hidden
  files and Show action buttons toggled independently.
- **A4a, done** Right-click on blank space below the tree showed New File
  and New Folder with Rename/Delete disabled. New Folder created
  `rootdir` at the root, selected and expanded. With the folder selected,
  **+File** created `rootdir/f1.txt` inside it and focused its tab. With
  the file selected, **+Dir** created `rootdir/d2` beside it, expanded.
  Right-click on docs → New File created `docs/nd.txt`. Right-click in
  the document showed no tree menu. F1 itself is unchanged.
- **A4c, done except pending save** A peer ede opened
  `/tmp/…/src/docs/a.txt` (the `/private/tmp` alias) and was dirtied with
  `y`. Main dirtied the same file directly. **Ren** renamed docs to
  renamed. The peer saved `yneedle` to `renamed/a.txt` and the main tab
  showed `*!` with “Changed on disk; local edits preserved”. Renaming the
  link one to uno changed only the link (`uno -> README.md`), and the
  direct README.md tab stayed put. Rename during a pending save is
  blocked because the timing can't be observed.
- **A5a, done** The Delete key on collapsed big showed “5200 files and 0
  folders” at once with Cancel focused. Escape dismissed it and all
  5,200 files remained. Counting and progress were still too fast to see.
- **A5b root** The blank-area menu disables Rename and Delete for the root.
- **A6b, done** Collapse rootdir, add `ext.txt` externally, expand:
  listed. Move src away: “Folder not found” and **Retry**. Retry while
  missing kept the message. Restore and Retry: the tree returned with
  renamed and rootdir expanded, and tab marks cleared. See F7.
- **A9a, done** Ordinary session (peer, one open tab) Current session
  found only the open tab's match (`1 of 1`). Unopened siblings were not
  searched.
- **A9c, done (cap variant)** In a cap session with `unique.txt` and
  `locked/z.txt` (mode 555), Replace All zebrafish → fish in Current
  session confirmed 2 matches in 2 unopened files and opened 2 dirty
  tabs. Saving z.txt opened “Save failed — work retained” with
  Permission denied. End, then Cancel dismissed it. A new search for
  capacity listed 70 rows with no Replaced labels, and the footer
  reproduced F5. The next Replace All confirmation started at the top.
  Home did not return there; see F8. Disk was unchanged.
- **Light profile, partial** The xterm.js theme was switched to a
  white-background ANSI palette. Tree, menu, delete dialog, Find and
  status rendered. See F9.

## F7 — Stale “File refresh unavailable” status after the folder returns (A6b)

After src was moved away and restored and **Retry** restored the tree,
the status line still read `File refresh unavailable: No such file or
directory (os error 2)` more than four seconds later. The peer process,
whose tab lived under src, showed the same text. Tab `!` marks had
cleared. Expected the status to clear or report recovery.

## F8 — Home and End scroll the Replace All confirmation down (A9c)

Open a Replace All confirmation (cap corpus, 70 unopened files). From
the top, each Home or End press scrolls the body down one line. Past
the content it shows blank lines. Up and PageUp scroll back. Reproduced
with Chrome keys (`ESC OH` and `ESC OF`) and with injected tmux keys.
Expected Home at the top and End at the last line. Start with
`scroll_text` at `src/app.rs:36`: only `Movement::Home`/`Start`
reset to zero, there is no upper limit, and the Home key apparently
reaches it as some other movement.

## F9 — Low-contrast accents in a light ANSI palette

With a white background and a Terminal.app-like palette (yellow
`#c7c400`, cyan `#00c5c7`, bright cyan `#60fdff`), the folder `>`/`v`
markers, **Ren** and Rename, and cyan folder names have low contrast.
The focused `>Cancel<` in the delete dialog uses bright cyan and is
nearly invisible; only the brackets show focus. The colors come from
the terminal palette, so confirm in native Terminal.app and iTerm2
light profiles before treating this as a defect.
