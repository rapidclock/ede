# Improvement Spec — Line numbers and a compact Go To

**Status** — Draft. All decisions below were approved in chat on 2026-12-20
and 2026-12-21, including fixes from an independent review of this spec.
Implementation waits for the user's go-ahead. No tests or code yet.
**Release** — Target `0.3.1`, a patch from `0.3.0` on `main` (stated by the
user). Development builds use `0.3.1-dev.N`. The user approved setting the
final `0.3.1` once CI passes on the PR.
**Branch** — `enhance/line_numbers`, based on `main` at `37f5bfc` (0.3.0).

## Current behavior (0.3.0)

- The document viewport has no line numbers. The only line indicator is
  `Ln N, Col M` in the status row. Each viewport row is one logical line
  (no soft wrap). Long lines scroll horizontally.
- Ctrl+G (`global.go_to`) opens Go To, a full-size modal dialog (up to 72×20
  cells) with a one-line field (`LINE[:CELL]`, from 1) and `[OK]`/`[Cancel]`
  at the bottom. An empty field shows `Enter a line number`, and malformed
  input shows `Use LINE[:CELL], starting at 1`.
- **Defect:** Go To moves the caret but does not scroll to it. On an 80×16
  window showing lines 1–12 of a 201-line file, Go To `150` leaves lines 1–12
  on screen while the status row shows `Ln 150, Col 1`. Reproduced on `37f5bfc`
  in tmux 3.4 on Linux. **Suspected cause, not yet confirmed:** closing the
  modal changes the layout, so the runtime submits `Action::Size`. That bumps
  the layout epoch and cancels the Go To layout that was revealing the caret.
  The cancelled layout's reveal request is then dropped, because
  `prepare_layout` keeps only an earlier *deferred* reveal. The following Size
  layout does not reveal the caret.
- **Defect:** A line past the end opens a `Details` dialog reading
  `Invalid text range` with a stray `[Retry refresh]` button.

## Requested outcome

### A. Line-number gutter

1. A gutter at the left of the document shows each visible row's logical line
   number. It is on by default.
2. **Settings → Editor → Line numbers** turns it on or off and saves the
   choice to `config.toml` as `[editor] line_numbers = true|false`.
3. A new command, `global.toggle_line_numbers` (**Menu → Settings → Toggle line
   numbers**), turns the gutter on or off and saves the change to
   `config.toml`. When the change cannot be saved, it applies to this window
   only and says why. The command has no default shortcut.
4. In Follow, stdin and remote tabs, numbers count the lines ede has retained.
5. Clicking or dragging on line numbers selects whole lines.
6. **Settings → Editor → Numbering** chooses **Absolute** (the default) or
   **Relative** numbers.

### B. Go To

1. Go To checks the line against the document before submitting. The prompt
   shows the valid range, and a line past the end gets `Last line is N` in the
   prompt instead of an error dialog.
2. Go To becomes a compact prompt instead of the full-size dialog.
3. Go To scrolls the target line into view.
4. The same Go To prompt accepts signed offsets, counted from the caret, for
   the line, the cell or both: `+5`, `-3:10`, `:+4` or `+5:-3`.

## Approved decisions

| Topic | Decision |
| --- | --- |
| Default | On. ede's own copy (Ctrl+C, Cut, and mouse selection with capture on) never includes the gutter. A terminal's native selection copies what is on screen, gutter included, so the README tells users to turn numbers off first. |
| Toggle scope | Save to `config.toml`, like Settings → Save. Fall back to this window only when saving is impossible, busy or fails. |
| Shortcut | No default chord. The command is rebindable in Settings → Keyboard Shortcuts and listed in Menu → Settings. |
| Gutter clicks | Select whole lines. A click selects the line, a drag selects whole lines, and Shift/Alt-click extends the selection to whole lines. |
| Go To range | Validate in the prompt and show the range in its title. |
| Stream numbering | Number the retained text continuously. This matches Ctrl+G and the status row's `Ln`. |
| Go To layout | Use a compact three-row prompt at the bottom right, like Find ([B2](#b-go-to-1)). |
| Go To scroll | Fix it in this improvement. An off-screen target lands about 80% down when below the view and about 20% down when above ([B3](#b-go-to-1)). |
| Numbering style | Offer Absolute and Relative and nothing else. Relative behaves like neovim's `number` + `relativenumber`: the caret's row shows its own line number, and every other row shows its distance from the caret ([details](#a-relative-numbering)). There is no separate Hybrid mode. |
| Relative caret number | In Relative mode, the caret's line number is bold and left-aligned, as neovim does, so it stands apart from the distances. |
| Relative Go To | Reuse the Go To prompt; there is no new dialog. Either part may be signed, and either may be left out. A signed line without a cell keeps the column, as Up and Down do. Lines out of range are refused, and cells clamp ([B1](#b-go-to-1)). |
| Gutter style | Dim (SGR 2) numbers in the theme's own text color, a bold caret number, and one blank column before the text, with no divider line. A fixed grey (`#808080`) with a `│` divider was compared in xterm on plain dark, plain light, Solarized Dark and Solarized Light themes. The grey matched the text on Solarized, where the text itself is grey, while dim stayed fainter than the text on all four. |
| Older builds | 0.3.0 and older reject a `config.toml` holding the new keys and fall back to defaults with a warning. Accepted, and kept small: ede writes `line_numbers` only when it is off and `line_number_style` only when it is relative. Returning to a default removes the key. |
| Long Go To titles | Widen the box to fit the title, up to the window width, then shorten the title ([B2](#b-go-to-1)). |
| Loading preview | Number the preview rows too ([Surfaces](#a-gutter)). |
| Toggle feedback | Short messages that fit a 40-column status row, with the full reason in Settings ([Toggle command](#a-setting-and-toggle)). |
| Toggle while busy | Always queue the save. It runs once settings are free, with the latest state, and gives up only on permanent failures. |
| Settings row after a failed save | `Show line numbers · On (this window: Off)`. |
| Settings placement | Settings → Editor. A `Line numbers` group holds **Show line numbers** and **Numbering**, followed by a `General` group with the existing rows. |

## Behavior

### A. Gutter

**Format.** A line number is right-aligned in `D` cells and followed by one
blank cell, so the gutter is `D + 1` cells wide. `D` is the larger of 3 and the
number of decimal digits in the document's current line count. Numbers use no
grouping separators, which matches Go To input. Line counting is the same as
for the status row and Go To: an empty buffer has line 1, and a trailing
newline starts another line.

```text
  1 fn main() {
  2     println!("hi");
  3 }
  4
```

**Style.** Numbers are dim (SGR 2). The caret's line number is bold and not
dim. The gutter uses no colors, so it keeps contrast on dark and light themes
and under `NO_COLOR`. Rows below the last line have an empty gutter. The whole
gutter, including the blank column, is the gutter for pointer purposes. It
never shows selection, search or syntax highlighting.

**Width rules.**

- The gutter shows only when at least 20 text columns remain beside it. This is
  the same minimum the folder panel leaves the document. A 40-column window
  with the folder panel widened to its maximum, half the window, has a
  20-column document and hides the numbers. At its default width the panel
  leaves 26 columns, and the numbers show. They return once there is room
  again. The setting stays unchanged.
- When the line count gains a digit past 999 (1,000, 10,000 and so on), the
  gutter widens by one cell and the text shifts right by one column.
- The gutter stays fixed while text scrolls horizontally. Caret reveal,
  horizontal reveal, the caret position, selection, search highlights and
  syntax colors use the text columns to the right of the gutter.
- The gutter can change width because it was turned on or off, the line count
  gained a digit, or a resize showed or hid it. When a layout's gutter width
  differs from the tab's previous view and the caret was visible, the caret
  stays visible. The view scrolls horizontally as little as needed and never
  scrolls vertically for this.

**Consistency.** The editor worker computes the gutter for each layout. It uses
the same snapshot and line count as the rows it lays out, so `D` is always
known when a view exists. The prepared view records the gutter width, and
drawing and pointer hits read that recorded width. As a result, drawing and
hits always agree, even while a stream grows.

**Surfaces.** Every editor tab shows the gutter: files, scratches, stdin,
Follow, remote and **Open Saved Version** tabs.

The read-only preview, shown while a large file loads, numbers its rows too.
The preview always starts at the file's first line, so its rows are lines 1 to
`k`:

- It uses Absolute numbering in either style, because there is no caret yet.
- Its gutter is `max(3, digits of k) + 1` cells wide and follows the same
  20-column rule.
- When loading finishes, the gutter widens only if the file has more lines
  than `D` digits can show. For example, a file of 1,000 or more lines widens
  it by one cell or more.

These surfaces show no gutter:

- `Preparing tab view`;
- the empty-session prompt;
- dialogs, Find windows and Find results.

The Find windows still overlay the bottom right of the document.

**Streams.** In stdin, Follow and remote tabs, numbers count the tab's retained
text from line 1. A follower reads the file from its start, so its numbers match
the file's own line numbers until the file is truncated or rewritten. After
that seam, new lines continue the count. Numbers stop growing when the capture
stops at its retention cap. While Follow is on, the view keeps the tail, and
the bottom row shows the last retained line's number.

### A. Relative numbering

With **Numbering · Relative**, the gutter changes as follows:

- **The caret's row** shows its own line number, bold and left-aligned in the
  `D` cells.
- **Every other row** shows its distance from the caret's line (1, 2, 3 …),
  right-aligned and dim. No row shows 0.
- **Which line counts as the caret's.** Distances are measured from the
  caret's line, which is the moving end of a selection.
- **Caret off screen.** When the caret's line is scrolled out of view, as
  after a wheel scroll, every visible row shows its distance and none is bold.
- **Width.** The gutter width rule is unchanged. No distance can exceed the
  line count, so the width depends only on the line count. Moving the caret or
  switching between Absolute and Relative never shifts the text.
- **Follow tabs.** Distances are measured from the caret wherever it was
  left. While the view follows the tail, the numbers grow as lines arrive.
- **What stays absolute.** Gutter clicks, the status row's `Ln`, and Go To
  without a sign still use absolute line numbers.

```text
  3   let a = 1;
  2   let b = 2;
  1   let c = 3;
42    let d = a + b + c;
  1   println!("{d}");
  2 }
```

The example shows the caret on line 42 with `D = 3`.

**Cost.** Each number is the absolute difference between a row's line and the
caret's line. Both values are already in the prepared view. Rendering computes
the numbers for the visible rows only:

- no text reads;
- no extra editor-worker work;
- no change to layout or input latency.

A caret move to another line already produces a new view. In Relative mode,
that move also rewrites the gutter cells, at most `rows × (D + 1)`: about 200
cells on a 50-row window. Ratatui sends only the cells that changed.

### A. Setting and toggle

**Config.** Two keys under `[editor]`:

- `line_numbers` is a boolean and defaults to `true`. A non-boolean value
  rejects the file with `editor.line_numbers: expected boolean`.
- `line_number_style` is `"absolute"` (the default) or `"relative"`, matched
  without regard to ASCII case. Any other value rejects the file with
  `editor.line_number_style: expected absolute or relative`.

Saves preserve unrelated TOML and comments, as Settings saves already do. To
keep files readable by older ede (see [Approved decisions](#approved-decisions)),
ede writes `line_numbers` only as `false` and `line_number_style` only as
`"relative"`. A save that returns either value to its default removes the key.
A key the user wrote by hand stays unless that value changes.

**Settings rows.** Settings → Editor gains two group headings. The Editor
section currently has none.

```text
Line numbers
  Show line numbers · On
  Numbering · Absolute
General
  Default line ending · LF
  Find match rows    [−]  3  [+]  1–10
```

- Enter or a click on **Show line numbers** flips On and Off in the draft.
  Enter or a click on **Numbering** switches between Absolute and Relative.
- Returning a row to its applied value restores the applied override state.
- Restore Defaults drafts On and Absolute.
- **Numbering** stays editable while numbers are off; it is the saved style.
- **Show line numbers** shows the saved value. When this window shows the
  other state, because a toggle's save failed or is still waiting, the row
  adds it, as in `Show line numbers · On (this window: Off)`. Narrow panes
  clip the label as they clip other rows.
- In safe mode the rows cannot be saved, like every other row.

**Toggle command.** `toggle_line_numbers` lives in the `global` context.
It is unbound by default, and its Menu label is **Toggle line numbers**
(**Menu → Settings**). The command has no effect while Settings or a dialog
owns input. It only turns numbers on and off. It never changes **Numbering**.

1. The command flips the gutter in this window immediately, and the status
   row shows `Line numbers on` or `Line numbers off`.
2. It then saves the new state to `config.toml`, following the key rules
   above. The save uses the applied settings and their verified base, through
   the same writer as Settings → Save.
3. **Queueing.** If any settings operation is running when the toggle is
   pressed, such as the initial read, a reload or another save, the toggle's
   save waits and runs once settings are free. The save uses the window's
   state at that moment, so the latest toggle wins. A second toggle while the
   toggle's own save runs is queued the same way. If a queued save would
   leave the file unchanged, nothing is written.
4. On success, the status row shows `Line numbers on (saved)` or
   `Line numbers off (saved)`.
5. On a permanent failure, the window keeps its state and stops trying:
   - `Line numbers off · not saved (read-only)`: safe mode, or no config
     directory.
   - `Line numbers off · unsaved (see Settings)`: no valid settings base (the
     read failed or was bypassed, or an earlier save was uncertain), or the
     write failed, for example because the file changed outside ede.
     Settings shows the full reason as its diagnostic.
6. When numbers are on but the window is too narrow to show the gutter, each
   message ends with ` · too narrow`, as in
   `Line numbers on (saved) · too narrow`.
7. Settings → Save or Reload replaces the window-only state only when it
   applies a different `line_numbers` value and no toggle save is waiting.
   Otherwise the window keeps its state, and a waiting save still runs
   afterwards.
8. Other open windows keep their state until they reload settings. New windows
   use the saved value.
9. While the initial settings read is running, the gutter follows the default
   (On).

### A. Pointer behavior in the gutter

These rules apply wherever document clicks apply today: mouse capture on, the
tab ready, and no pending guard. Elsewhere, gutter clicks are ignored like
document clicks.

- **Click** on a number selects that logical line, as a triple-click does. The
  selection runs from the line start to its end and excludes the line ending.
  Gutter clicks do not count toward double- or triple-clicks.
- **Drag** from a number selects whole lines from the pressed line to the line
  under the pointer, even when the pointer moves over the text. Dragging below
  the pressed line selects from its start to the hovered line's end. Dragging
  above it selects from the hovered line's start to the pressed line's end. A
  drag past the top or bottom of the document autoscrolls vertically, as a
  text drag does. It never scrolls horizontally.
- **Shift-click or Alt-click** on a number extends the selection to whole
  lines. The selection's anchor line becomes the fixed end, and the clicked
  line becomes the other end.
- **Text drag into the gutter.** A drag that started in the text puts the caret
  at the first visible text column of the hovered row. When the view is
  scrolled horizontally, it autoscrolls left.
- **Click on an empty gutter row** (below the last line) behaves like a click
  on the empty text area: it places the caret at the end of the document.
- Mouse wheel events over the gutter scroll the document, as before.

### B. Go To

**B1. Input and validation.** The field takes `[LINE][:CELL]`. At least one
part must be present.

- **Parts.** Each part is either a plain number counted from 1, or a signed
  offset (`+N` or `-N`, with ASCII signs and N ≥ 0) counted from the caret.
- **The caret.** For a selection, the caret is its moving end. Go To clears the
  selection, as it does today.
- **Spaces.** Leading and trailing spaces are ignored. Any other character,
  including a space inside the input, is malformed.

| Part | Plain `N` | `+N` or `-N` | Left out |
| --- | --- | --- | --- |
| Line | line N | the caret's line ± N | the caret's line (needs `:CELL`) |
| Cell | cell N | the caret's cell ± N, applied on the target line | cell 1 after a plain line; the kept column after a signed or omitted line |

The **kept column** is the cell that Up and Down keep: the caret's cell, or
the wider cell an earlier vertical move remembered. If the target line is
shorter, the caret goes to the line's end. The move keeps remembering the
column, so a later move onto a long enough line returns to it, as with Up and
Down. A move that names a cell clears the remembered column, as Go To does
today.

Examples, with the caret at `Ln 20, Col 12`:

| Input | Line | Cell |
| --- | --- | --- |
| `40` | 40 | 1, the start of the line (unchanged) |
| `40:10` | 40 | 10 |
| `40:+3` | 40 | 15 |
| `+5` | 25 | 12, the kept column |
| `+5:10` | 25 | 10 |
| `+5:-3` | 25 | 9 |
| `-5:+2` | 15 | 14 |
| `:10` | 20 | 10 |
| `:+10` | 20 | 22 |
| `+0` | 20 | 12, so nothing moves |

**Lines are strict.** A line that does not exist keeps the prompt open with a
message. The line usually comes from the gutter, so landing on another line
without notice would mislead.

| Field | Message |
| --- | --- |
| empty | `Enter a line number` (unchanged) |
| malformed, including `0` as a plain line or cell, `+`, `5:`, `:`, `+-3` and `a` | `Use LINE[:CELL]; ± for relative` (was `Use LINE[:CELL], starting at 1`) |
| plain line past the end | `Last line is 201` |
| signed line past the end | `Only 181 lines below`, `Only 1 line below` or `No lines below` |
| signed line before line 1 | `Only 19 lines above`, `Only 1 line above` or `No lines above` |

Numbers too large to count are out of range: a plain line gets
`Last line is N`, and a signed line gets the `Only …` message.

**Check order.** Checks run in table order, and the first failure is shown:
empty, then malformed, then the range. For example, `999:abc` is malformed
rather than past the end. A message stays until the field is edited, so the
title's range can grow on a stream while an older `Last line is N` is still
shown.

**Cells clamp.** Cells are screen cells, the same as the status row's `Col`:

- A target past the line's end goes to the end, and a target before cell 1
  stays at cell 1. A cell too large to count goes to the end.
- No message is shown; `Col` in the status row shows where the caret landed.
  This matches Go To and the arrow keys today, and it keeps `+5:40` working
  across lines of different lengths.
- A tab or wide character spans several cells. A target inside one lands on
  its nearest edge, with ties going before, as today.

**Title.** The prompt's title shows the syntax and the active tab's current
line count, as in `Go to [±]line[:[±]cell] · 1–201`. While the count is
unknown, the title omits the range. A stream's range can grow while the prompt
is open, and the title follows it. [B2](#b-go-to-1) covers titles too long for
the box.

**Resolution.** The editor resolves both parts, because it alone knows the
caret's current position and the document's current length.

- **Window checks.** The window checks the field before submitting, so errors
  appear in the prompt. It uses the caret's line and the line count it already
  shows in the status row.
- **Pending input.** If keys typed before Enter are still waiting for the
  editor, for example Down, Down, Ctrl+G and `+5` typed quickly, the window
  waits for the editor to catch up before checking. Meanwhile the prompt's
  bottom border shows `Working…`, and Escape still cancels. This way a
  relative move counts from the position those keys produced.
- **Unknown values.** When the window does not know the caret's line or the
  line count, it skips the range check and submits.
- **What the editor gets.** The editor receives the line target (plain,
  signed, or the caret's line) and the cell target (plain, signed, cell 1, or
  the kept column). It resolves them against the caret and document at that
  moment. The UI thread reads no text.
- **Late changes.** The line can be out of range by the time the editor sees
  it, for example after an edit in a shared session's other window, or when
  the range check was skipped. The editor then moves to the nearest line and
  the status row says why: `Last line is N` past the end, or
  `First line is 1` before the start. No `Invalid text range` dialog opens.
- **Follow.** As today, a Go To that moves the caret turns Follow off.

**B2. Compact prompt (placement approved 2026-12-20).** Go To becomes a
three-row box at the bottom right of the document area, where the Find window
opens. The box has a top border with the title and `[×]`, a row holding the
field and `[Go]`, and a bottom border. The rest of the document stays
visible.

- **Size and place.** The box is as wide as the document area, but at least 40
  cells, at most 42 cells, and never wider than the window. This is Find's
  width rule with a 42-cell cap.
- **Long titles.** When the title and `[×]` do not fit, the box grows to fit
  them, up to the window width. This happens at 40 cells from 100,000 lines,
  and at 42 cells from 10,000,000. If the title still does not fit, it becomes
  `Go to · 1–N`, and then `Go to`. Its right edge lines up with the document's
  right edge. Its bottom border sits on the last document row, just above the
  status rule. When the document area is narrower than the box, as with a
  folder panel at 40 columns, the box extends left over the panel, as Find
  does.
- **Contents.** The top border holds the title (prompt and range) and a red
  `[×]` at its right end, in the same place as Find's `[×]`. The field row
  holds the field and, at its right, `[Go]`. Errors appear in red on the bottom
  border.
- **Keys and mouse.** Tab, Shift+Tab, F6 and Shift+F6 cycle field → `[Go]` →
  `[×]`. The field keeps the existing editing and paste behavior.
  - Enter in the field, Enter on `[Go]`, and a click on `[Go]` submit.
  - Enter on `[×]`, a click on `[×]`, and Escape cancel.
  - A click outside the box cancels and does nothing else, as for other
    dialogs.
- **With Find open.** Go To is modal. While it is open it covers the expanded
  Find window, or the minimized Find bar, in the same corner. Find returns
  unchanged when Go To closes.

80×24 terminal, gutter on, while typing:

```text
 18 line 18                           ┌ Go to [±]line[:[±]cell] · 1–201 ────[×]┐
 19 line 19                           │150█                                [Go]│
 20 line 20                           └────────────────────────────────────────┘
────────────────────────────────────────────────────────────────────────────────
Ready                      │ Ln 1, Col 1 │ 201 lines · 1.7 KiB │ LF │ Plain Text
```

With a line past the end:

```text
 18 line 18                           ┌ Go to [±]line[:[±]cell] · 1–201 ────[×]┐
 19 line 19                           │999█                                [Go]│
 20 line 20                           └ Last line is 201 ──────────────────────┘
```

At the 40×8 minimum, the box spans the window and covers three of the four
document rows:

```text
│long.t… ×│ [Sess…] [Tabs] [Menu] [Quit]
────────────────────────────────────────
  1 line 1
┌ Go to [±]line[:[±]cell] · 1–201 ──[×]┐
│150█                              [Go]│
└──────────────────────────────────────┘
────────────────────────────────────────
Ready    │ Ln 1, Col 1 │ LF │ Plain Text
```

**B3. Reveal (approved 2026-12-20).** After Go To, the target line is on
screen with some context around it.

- If the target line is already visible, the view does not move vertically.
- Let `H` be the number of visible document rows. While Find is expanded,
  this is the number of rows above its window. Let `m = round((H − 1) / 5)`,
  computed as `(H − 1 + 2) / 5` in integer division.
- **Below the view.** The target becomes row `H − 1 − m` (0-based), about 80%
  of the way down, leaving `m` rows below it.
- **Above the view.** The target becomes row `m`, about 20% of the way down,
  leaving `m` rows above it.
- **Clamping.** Near the start of the document, the view stops at line 1.
  Near the end, it scrolls no further than needed to show the last line, so the
  80% rule never adds empty rows past the end.
- **Examples.** At `H = 20`, `m = 4`: a target below lands on row 15 and a
  target above on row 4. At the 40×8 minimum, `H = 4` and `m = 1`: the rows
  are 2 and 1.
- **Horizontally,** the target cell is revealed with the existing minimal
  scroll. A plain line without a cell targets cell 1, so the view scrolls back
  to the left edge. A kept column or signed cell uses the same minimal scroll.
- **Scope.** This placement applies only to Go To, including its late-change
  clamp. Caret movement and Find navigation keep their current reveal rules.
- **Superseded layouts (all reveals).** The suspected cause of the Go To defect
  is not Go To-specific. It drops any reveal whose layout is superseded before
  it finishes, for example when a Find result opens in a new tab. The fix is
  general:
  - A reveal that a later Size, tab switch, tab cycle, tab removal or guard
    action supersedes carries over to that tab's next layout, with its
    placement (minimal, or B3 for Go To).
  - An explicit wheel or autoscroll `Scroll` that arrives in between still
    wins, and it drops the carried reveal, because it positions the view
    itself.
  - The cause is confirmed by a failing test before the fix. If the test shows
    another cause, this section is revised first.

## Scope and constraints

- Rust only. No new dependencies.
- Unchanged:
  - minimum window size (40×8);
  - status row fields;
  - Find windows and results;
  - copy, cut and paste contents;
  - recovery and checkpoint data, and the session format.
  Line-number state is not stored in sessions.
- Rendering reads only prepared views; the UI thread does no text reads. The
  gutter only needs the line count and the visible rows' indexes, which layout
  already has.
- Existing keymap rules apply. `toggle_line_numbers` joins the README keymap
  table, which a unit test checks against the defaults.

## Acceptance criteria

- **A1. Default display.** With no config file, an opened file shows
  right-aligned numbers in a gutter of `max(3, digits) + 1` cells:
  - text starts after the gutter, and rows past the end are blank;
  - the caret's number is bold and the other numbers are dim;
  - the gutter never takes selection, search or syntax highlighting;
  - scratch, stdin, remote and Open Saved Version tabs show it too;
  - a large file's loading preview numbers its rows from 1;
  - the empty-session prompt, `Preparing tab view`, and dialogs show none.
- **A2. Width.** The gutter grows from 4 to 5 cells at line 1,000. It is hidden
  when fewer than 20 text columns would remain, and it returns after a resize.
  Horizontal scrolling leaves the gutter in place. A visible caret near the
  right edge stays visible when the gutter appears or widens, without
  vertical scrolling.
- **A3. Text geometry.** The following all use the text columns beside the
  gutter:
  - caret placement and the terminal cursor;
  - horizontal and vertical reveal;
  - selection, search and syntax painting;
  - clicks and drags on text.

  This holds with and without the folder panel and with the Find window open.
- **A4. Streams.** A Follow tab numbers its retained lines from 1, keeps the
  last number on the bottom row while following, and continues numbering after
  a truncation seam. Stdin tabs number their retained lines. In Relative mode,
  a following tab's distances grow as lines arrive.
- **A5. Settings.** `[editor] line_numbers = false` hides the gutter, and
  `line_number_style = "relative"` selects Relative. Invalid values are
  rejected with the stated diagnostics. The two Settings rows and their headings
  appear as shown, and they toggle, save, reload and restore defaults as
  described. Saves preserve unrelated TOML and comments. They write only
  non-default values and remove a key returned to its default.
- **A6. Toggle command.** The command is listed in Menu → Settings and is
  unbound by default. It can be bound in config. Its effects:
  - it flips the window at once and never changes Numbering;
  - it does nothing while Settings or a dialog owns input;
  - its save waits for the initial read, a reload or another save, and the
    latest state wins;
  - success, read-only, and unsaved show their stated messages, plus
    ` · too narrow` when the gutter is hidden;
  - after a failed save, the Settings row shows `(this window: …)`;
  - a Settings save or reload that changes the value replaces a window-only
    state only when no toggle save is waiting.

  An ordering test holds a settings operation open while two toggles arrive,
  then releases it and checks that exactly the final state is written.
- **A7. Gutter pointer.** With mouse capture on, these hold:
  - a click on a number or the blank column selects the line, as a
    triple-click does, and does not count toward multi-clicks;
  - a drag selects whole lines both ways, autoscrolls vertically, and never
    scrolls horizontally;
  - Shift-click and Alt-click extend to whole lines;
  - a text drag into the gutter hits the first visible column and autoscrolls
    left when the view is scrolled;
  - a click on an empty gutter row places the caret at the end;
  - the wheel over the gutter scrolls the document.

  With capture off, the gutter receives no clicks.
- **A8. Go To validation.** The title shows the syntax and `1–N`. It omits the
  range while the count is unknown and follows a growing stream. Each row of
  B1's message table keeps the prompt open with its stated message, including
  numbers too large to count. Other rules:
  - checks follow the stated order;
  - a message clears when the field is edited;
  - with an unknown count, the input submits unchecked.

  A failing test first shows the `Invalid text range` dialog on 0.3.0. After
  the fix, a line out of range that reaches the editor moves to the nearest
  line with the stated status message and opens no dialog.
- **A9. Compact prompt.** The layout matches B2 at 80×24, at 40×8, with a
  folder panel and with Find open. This includes:
  - focus cycling, and Enter on each control;
  - clicks on `[Go]` and `[×]`;
  - the outside click;
  - inline errors and `Working…`;
  - title widening and shortening at 100,000 and 10,000,000 lines.
- **A10. Go To reveal.** A test first reproduces the off-screen Go To on
  0.3.0. Then Go To places a target below the view at row `H − 1 − m` and a
  target above at row `m`. It leaves a visible target in place, clamps at both
  document ends, and accounts for an expanded Find window. This is checked
  through the real prompt in a PTY and when a Size action supersedes the reveal
  layout. A wheel scroll that supersedes the reveal still wins. A second path
  is checked too: a Find result that opens in a new tab reveals its match
  after a superseding layout. Caret moves and Find navigation keep their
  minimal reveal.
- **A11. Docs.** The README covers:
  - the gutter;
  - Absolute and Relative numbering;
  - both settings and their config keys;
  - the toggle command and its keymap row;
  - Go To's input forms, range, messages and compact prompt;
  - the native-selection note in the Apple Terminal copy instructions.
- **A12. Relative numbering.** In Relative mode:
  - the caret's row shows its absolute line, bold and left-aligned;
  - other rows show their distance, dim and right-aligned, with no 0;
  - after a wheel scroll that hides the caret, every row shows a distance and
    none is bold;
  - moving the caret, or switching styles, never changes the gutter width;
  - a selection measures from its moving end.

  Gutter clicks still select the absolute line.
- **A13. Go To input.** These hold with numbers on or off:
  - every example in B1 lands where its table says;
  - a signed line without a cell keeps the column across a shorter line and
    returns to it on a long enough one;
  - cells clamp at the line's end and at cell 1, and land on a tab's or wide
    character's nearest edge;
  - every target is revealed by B3;
  - relative moves count from the editor's caret. An ordering test sends Down,
    Down, Ctrl+G and `+5` before the editor catches up, and the caret lands 7
    lines below where it started;
  - a line that went out of range after the window's check moves to the
    nearest line with the stated status message.
- **A14. Regression.** The CI checks pass on Ubuntu and macOS: formatting,
  Clippy, the locked suite, and the ignored tmux and X11 tests. The manifest,
  lockfile and `ede --version` agree on the final version.

## Open questions

None. Implementation waits for the user's go-ahead.

## Out of scope

- A separate Hybrid numbering mode; Relative already shows the caret's line number.
- Counted cursor motions such as vim's `5j`. Relative Go To covers that need.
- Per-tab line-number state.
- Clickable numbers in Find results.
- Folding markers or other gutter content.

## Validation record

Pending: no checks have run, because the spec is still a draft. Each check is
written first and must fail for the expected reason before its code changes.
Planned checks by criterion:

| Criterion | Planned checks |
| --- | --- |
| A1 | Unit: gutter width, numbers, styles and empty rows from a prepared view (`text`, `ui`); preview numbering (`ui`). PTY: default gutter on a file, a scratch and a stdin tab; none on the empty-session prompt. |
| A2 | Unit: visibility threshold and the growth at 1,000 lines (`text`); caret kept visible when the gutter width changes (`editor`). PTY: narrow hiding and return after a resize. |
| A3 | Unit: reveal, cursor and hits use the text columns, with and without a folder panel and with Find open (`text`, `app`, `ui`). |
| A4 | PTY: a Follow tab while following, across a truncation seam, in both numbering styles; a stdin tab. |
| A5 | Unit: parsing and diagnostics, minimal-footprint saves that preserve comments, rows, headings, and Restore Defaults (`settings::file`, `settings_ui`). PTY: a config file with both keys. |
| A6 | Unit: every toggle outcome and message, `(this window: …)`, and replacement by Settings (`app`); an ordering test that holds a settings operation open across two toggles (`app`). PTY: the toggle with a writable config and in `--safe-config`. |
| A7 | Unit: gutter hits and line gestures (`app`, `editor`). PTY: click, drag both ways with autoscroll, Shift-click, a text drag into the gutter, and capture off. |
| A8 | Unit: parsing, check order, messages and their clearing (`app`). A failing-first editor test for the `Invalid text range` dialog, then the late-change clamp (`editor`). PTY: the range title and past-the-end messages. |
| A9 | Unit: box geometry, title widening and shortening, focus and button hits (`ui`, `app`). PTY: the prompt at 80×24 and 40×8, with a folder panel and with Find open. |
| A10 | A failing-first PTY test for the off-screen Go To. Unit: B3 placement and clamps; a reveal carried past a superseding Size; a wheel scroll that wins; a Find result opened in a new tab (`editor`). |
| A11 | Review of the README against this spec. The unit test that checks the README keymap table (`settings::keys`). |
| A12 | Unit: Relative numbers, alignment and bolding, including an off-screen caret and a selection (`ui`). PTY: moving the caret and a wheel scroll. |
| A13 | Unit: every B1 example, the kept column, cell clamps and wide characters (`editor`, `app`); an ordering test with Down, Down, Ctrl+G and `+5` sent before the editor catches up (`app` with the editor bridge). PTY: signed lines and cells. |
| A14 | The full CI workflow on the PR, and locally: formatting, Clippy, the locked suite, and the tmux and X11 tests on Linux. |

Existing PTY tests that assume text starts at column 0 are adjusted where
needed.

**Live check:** tmux 3.4 on Linux in this environment at 80×24 and 40×8. Live
macOS terminals are not available here, so on macOS the dim rendering and the
look are not checked. The CI job covers macOS behavior only.

**Latency:** the CI interactive benchmarks report input latency and now run
with the gutter on by default. This record will compare their p50 and p95
with the same CI runs on `main` at `37f5bfc`.
