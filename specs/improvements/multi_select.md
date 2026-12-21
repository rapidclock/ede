# Improvement Spec — Multiple carets and Select Next Occurrence

**Status** — Implemented, independently reviewed and finalized as `0.3.2` on
`enhance/multi_select` (PR 58). The user settled every behavior decision and
authorized implementation on 2026-12-21, with this order: implement,
independent review, green CI, final version, green CI again, then the user's
final review and squash to `main`. Next: the user's final review. See the
[validation record](#validation-record) for what has run.
**Release** — Target `0.3.2`, a patch from `0.3.1` on `main` (stated by the
user). Development builds use `0.3.2-dev.N`.
**Branch** — `enhance/multi_select`, created from `main` at `37f5bfc`
(`0.3.0`). `main` at `ec2f135` (`0.3.1`, the
[line-number improvement](line_numbers.md)) was merged in on 2026-12-21, and
this spec describes behavior on top of it.

## Current behavior (0.3.1 baseline)

- A tab has one caret and one selection: an anchor and a caret offset
  (`Position` in [`src/text.rs`](../../src/text.rs)). Each tab keeps its own
  while the window is open, and relaunch restores it.
- Click places the caret and drag selects. Shift-click extends the selection
  from its anchor, and so does Alt-click, which `0.1.8` added because Ptyxis
  and Windows Terminal keep Shift-click for themselves
  ([Mouse selection, A4](mouse-selection.md)). In `0.3.1` both also extend to
  whole lines on a line number. Ctrl+click and Ctrl+Alt+click act as plain
  clicks.
- Typing, Enter, Tab, Backspace, Delete, Paste and Cut replace one range. Each
  edit is one undo step, and Undo and Redo restore the caret and selection.
- Copy with no selection reports `No selection`.
- Escape in the document clears the selection.
- Ctrl+D, Ctrl+K, Ctrl+L, Ctrl+P, Ctrl+T and Ctrl+U are unbound. Ctrl+E is
  `global.focus_folder_panel` (since `0.3.0`).
- Find highlights matches in the visible rows with a yellow background and the
  current match in magenta. Nothing marks other occurrences of selected text.

## Requested outcome

Both parts apply to one tab's document. Nothing spans tabs or the folder.

### A. Multiple carets

1. A modified click adds a caret, like Sublime Text or IntelliJ. The modifier
   is configurable.
2. Arrow keys move every caret the same way. A caret that passes the end of
   its line continues on the next or previous line, and stops at the start or
   end of the document.
3. Typing inserts the same text at every caret. Backspace, Delete, Enter (with
   the document's line ending), Tab and the rest of the editing keys act at
   every caret.

### B. Select next occurrence

1. Ctrl+D selects the next occurrence of the selected text, as in Sublime
   Text. Repeated presses keep adding occurrences. When none is left, a status
   message says so.
2. The selected occurrences are ordinary multiple selections: an arrow key
   turns each into a caret on the side the arrow points to, and typing
   replaces them all.
3. *Added in review:* **Skip occurrence** and **Select all occurrences**.

### C. Occurrence hints (added by the user on 2026-12-21)

1. While Ctrl+D is in use, the other occurrences are marked so the user can
   see what the next press will select or skip. The next one is marked more
   strongly.
2. Whenever there is a selection, every other occurrence of it is marked.

See [C. Occurrence hints](#c-occurrence-hints) for the evaluation and the
form that fits a terminal.

## Decisions

### Approved (2026-12-21, in chat)

| Topic | Decision |
| --- | --- |
| Add-caret click | **Ctrl+click** by default, as in Sublime. The user first chose Ctrl+Alt+click, then changed to Ctrl+click after finding it reaches all three of their terminals. Shift-click and Alt-click keep extending the selection exactly as in `0.3.1`. |
| Click setting | **Settings → Editor → Add-caret click**: `Ctrl`, `Ctrl+Alt`, `Alt` or `Off`. Alt-click stops extending only when `Alt` is chosen. |
| Occurrence matching | Sublime rules. Always case-sensitive. Started from a bare caret, the first press selects the word and later presses match whole words. Started from a selection the user made, later presses match that text anywhere. The search wraps past the end of the document. |
| Copy and Cut | The selections are joined top to bottom, one per line. |
| Paste | One clipboard line per caret when the line count equals the caret count. Otherwise the whole clipboard at every caret. |
| Extra commands | **Skip occurrence** and **Select all occurrences** are in scope. |
| Skip shortcut | Ctrl+E. **Focus Folder Panel** moves from Ctrl+E to Ctrl+T. |
| Select-all shortcut | Ctrl+L. |
| Next-occurrence shortcut | Ctrl+D, as requested. |
| Relaunch | Extra carets need not survive a restart. Only the primary is saved (P9). |
| Occurrence hints | Wanted, in a form a terminal can draw. They show only when the selection is exactly one word, as in Sublime. Ctrl+D itself keeps working on any selection, including a single space. Hints mark whole-word occurrences only, as Sublime does. On by default. |
| Word | Sublime's rule: letters, digits and underscores; hyphens, other punctuation, spaces and line endings separate words. See [Words](#words). |

### Accepted defaults

Chosen by the author and accepted by the user on 2026-12-21.

| # | Topic | Proposal |
| --- | --- | --- |
| P1 | Primary caret | The most recently added selection is the *primary*. It owns the terminal cursor, the status row's `Ln`/`Col`, the bold or relative line number, view reveal, and where Find and Go To start. |
| P2 | Merging | Carets that meet become one, as in Sublime. See [Selection set](#selection-set). |
| P3 | Limit | At most 1,000 selections per tab. |
| P4 | Escape | The first Escape drops every caret except the primary, which keeps its selection. A second Escape clears that selection, as today. |
| P5 | Other carets on screen | Reverse video on the caret's cell. The terminal has one real cursor, and the primary keeps it. |
| P6 | Status row | The cursor field reads `Ln 12, Col 8 · 3 carets` while there is more than one. |
| P7 | Word | One rule for this whole improvement, defined under [Words](#words): letters, digits and underscores. It is Find's **Whole word** rule and Sublime's default. Double-click keeps its own rule. Approved 2026-12-21. |
| P8 | Extend clicks | With several selections, Shift-click and Alt-click extend the primary and keep the others. |
| P9 | Persistence | Only the primary is saved for relaunch, recovery and moved tabs. The session catalog format does not change. |
| P10 | Outside changes | When the text changes other than by this tab's own caret edits, Undo or Redo, the extra carets are dropped. Appended stream text keeps them. |
| P11 | Vertical moves | Up, Down and the page keys move from each selection's caret end, as the single caret does today. |
| P12 | Key compatibility | A new default steps aside for a chord the user's file already gives another command, as the folder defaults did in `0.3.0`. |

## Terminal delivery

No click modifier reaches ede in every terminal, which is why the setting
exists. The four shortcuts are single control bytes and need no enhanced
keyboard protocol.

| Input | Finding | Evidence |
| --- | --- | --- |
| Ctrl+Alt+click, Alt+click | The SGR mouse protocol reports Shift, Alt and Ctrl on each event. xterm passes Alt and Ctrl+Alt clicks to the application. iTerm2 treats Option as "bypass mouse reporting", so neither arrives there. | [xterm notes](https://terminalguide.netlify.com/mode/p1002), [iTerm2 profile settings](https://iterm2.com/documentation-preferences-profiles-terminal.html) |
| Ctrl+click | xterm keeps plain Ctrl+click for its own menus. iTerm2 opens its context menu unless **Ctrl-click reported to apps** is enabled. | Same xterm notes, [iTerm2 pointer settings](https://iterm2.com/documentation-preferences-pointer.html) |
| Ctrl+Alt+click in macOS Terminal | Arrives with button code 24 (Ctrl+Alt+left). One click produced two press reports and one release at the same cell. | User's raw-protocol test, 2026-12-21 |
| Ctrl+Alt+click in the user's Ubuntu terminal | Arrives with button code 24, one press and one release. | User's raw-protocol test, 2026-12-21 |
| Ctrl+Alt+click in iTerm2 | Does not arrive. It opens iTerm2's context menu, also with **Ctrl-click reported to apps** enabled, because Option bypasses mouse reporting. | User's test, 2026-12-21 |
| Ctrl+click in macOS Terminal, the user's Ubuntu terminal and iTerm2 | Arrives in all three while mouse reporting is on. iTerm2 needs **Ctrl-click reported to apps** enabled. | Reported by the user, 2026-12-21 |
| Alt+click in those terminals; all three clicks in Windows Terminal, kitty, xterm and tmux | Not verified live. | Live checks in [A9](#acceptance-criteria) |
| Ctrl+D, Ctrl+E, Ctrl+L, Ctrl+T | Portable. Each is one control byte and passes `Chord::portable` in [`src/settings/keys.rs`](../../src/settings/keys.rs). | Code |
| Ctrl+Shift+D (considered for Skip, rejected) | Sends the same byte as Ctrl+D without an enhanced keyboard protocol, and is Windows Terminal's default for Duplicate Tab. | [Windows Terminal actions](https://learn.microsoft.com/en-us/windows/terminal/customize-settings/actions) |

Advice per terminal, for the README: iTerm2 users enable **Ctrl-click
reported to apps**. xterm users choose `Ctrl+Alt`, because xterm keeps plain
Ctrl+click for its menus. Everyone else keeps the default `Ctrl` until a live
check says otherwise.

The raw-protocol test turns on mouse reporting, prints what the terminal
sends for a click, and is stopped with Ctrl+C:

```sh
printf '\033[?1000h\033[?1006h'; cat -v
printf '\033[?1000l\033[?1006l'
```

The first number of a report such as `^[[<24;56;21M` is the button code: 8 is
Alt, 16 is Ctrl and 24 is Ctrl+Alt with the left button.

## Behavior

### Selection set

A tab holds one or more *selections*. Each has an anchor and a caret at
grapheme boundaries; a selection whose anchor equals its caret is a bare caret.
One selection is the primary (P1). A tab with one selection behaves exactly as
in `0.3.1`.

**Order.** Selections are kept in document order. "Top to bottom" and "the
i-th selection" below refer to that order.

**Merging (P2).** After every change, two selections become one when:

- they share at least one byte;
- both are bare carets at the same offset; or
- one is a bare caret inside or at either edge of the other.

Two non-empty selections that only touch stay separate, so `aa|aa` can hold
two adjacent occurrences. The merged selection covers both. It is primary if
either was, and its caret is on the side the primary's caret was on, or the
first selection's when neither was primary.

**Limit (P3).** A tab holds at most 1,000 selections. An action that would add
one past the limit changes nothing and reports `Caret limit reached (1,000)`.

**Primary after removal.** When the primary is removed, the selection before
it in document order becomes primary, or the one after it when it was first.

### Words

*Approved 2026-12-21: Sublime's behavior.*

A *word* is a run of word characters: letters and digits of any script,
underscores, and the marks that combine with them. Everything else ends a
word: spaces, tabs, punctuation (hyphens included) and line endings. A word
never spans lines. This is the rule Find's **Whole word** option already
uses, and it matches Sublime's default separators.

| Text | Words |
| --- | --- |
| `foo bar` | `foo`, `bar` |
| `file_name`, `_private`, `x2` | one word each |
| `foo.bar()` | `foo`, `bar` |
| `my-file_name` | `my`, `file_name` |
| `--flag=on` | `flag`, `on` |

Three things use it:

- expanding a bare caret ([Step 1](#b-select-next-occurrence));
- whole-word matching: a match counts when the characters directly before and
  after it are not word characters;
- deciding when [hints](#c-occurrence-hints) show.

Double-click selection keeps its `0.1.8` rule, which joins inner hyphens and
underscores and drops them at the edges: it selects all of `my-file_name`, and
`private` in `_private`. A double-clicked `my-file_name` is therefore not one
word here. It is a selection the user made, so Ctrl+D matches it anywhere and
it gets no hints.

### A. Pointer

The *add-caret click* is a left click on document text with exactly the
configured modifiers (Ctrl by default) while mouse capture is on.

| Click lands on | Result |
| --- | --- |
| Text outside every selection | A bare caret is added at the nearest character boundary, as a plain click would place it. It becomes primary. |
| A bare caret, or anywhere inside a non-empty selection, including its edges | That selection is removed. With only one selection, nothing happens. |
| Rows below the last line | A caret is added at the end of the document, or the caret there is removed. |
| A line number | Nothing. |

- Add-caret clicks do not count toward double-click or triple-click
  sequences, and they end a sequence in progress.
- Dragging after an add-caret press does nothing more.
- One add-caret click acts once. A second press report at the same cell that
  arrives before the button's release is ignored, so a terminal that reports
  the press twice, as macOS Terminal was seen to, adds one caret instead of
  adding and removing it. A press at another cell is a new click, even if the
  earlier release was never reported.
- A plain click, drag, double-click, triple-click or line-number click leaves
  one selection, exactly as in `0.3.1`.
- Shift-click and Alt-click extend the primary from its anchor and keep the
  other selections (P8). Selections the primary grows over merge into it. On a
  line number they extend the primary to whole lines.
- The wheel scrolls without changing selections.
- Each add-caret click carries the view's revision and geometry, as clicks do
  today. A click against a view that has since changed is ignored with the
  existing `Selection ignored: view changed; retry` message.

**Setting values.**

| Value | Ctrl+Alt+click | Alt+click | Ctrl+click |
| --- | --- | --- | --- |
| `Ctrl` (default) | Plain click | Extends | Adds a caret |
| `Ctrl+Alt` | Adds a caret | Extends | Plain click |
| `Alt` | Plain click | Adds a caret | Plain click |
| `Off` | Plain click | Extends | Plain click |

"Plain click" and "Extends" are the `0.3.1` behavior of that click.

### A. Movement

Every movement command applies the existing single-caret rule to each
selection independently, then merges. Shift extends each selection from its
own anchor.

| Command | Each selection |
| --- | --- |
| Left / Right | A non-empty selection collapses to its start (Left) or end (Right). A bare caret moves one grapheme, crossing to the previous or next line at a line edge. At the start or end of the document it stays. |
| Up / Down | Moves one line from the caret end (P11), keeping that caret's own preferred column across repeated vertical moves. On the first or last line it stays where it is. |
| Home / End | To the start or end of the caret's line. |
| Page Up / Page Down | Moves by one page from the caret end. The view scrolls by a page, as today. |
| Ctrl+Home / Ctrl+End | To the start or end of the document, so all carets merge into one. |

- The view reveals the primary after the move.
- The move is all or nothing. If the text needed for any caret cannot be read
  or the read is cancelled, no caret moves.
- A Follow tab stops following when any caret moves, as today.

### A. Editing

Typed text, Enter, Tab, Backspace, Delete, Paste and Cut act on every
selection in one atomic edit.

- **One edit.** All ranges go into one storage transaction. It produces one
  revision and one undo step. If the transaction fails or is cancelled, the
  text and every caret are unchanged and the existing error is reported.
- **Insertions.** Typed text and Tab replace each selection with the same
  text. Enter inserts the line ending the single caret would insert today: the
  document's first line ending, or the configured default for a document
  without one.
- **Backspace and Delete.** A non-empty selection is deleted. A bare caret
  deletes the previous or next grapheme, with a CRLF pair as one unit. A bare
  caret at the start (Backspace) or end (Delete) of the document does nothing.
  If no selection has anything to delete, no edit is made.
- **Carets afterwards.** Each selection becomes a bare caret after its own
  inserted text, or at its deletion point. Carets that now meet are merged.
- **Undo and Redo.** One Undo restores the text and the whole selection set
  from before the edit, including which selection was primary. Redo restores
  the set from after it.
- **Read-only tabs.** Follow, stdin and remote tabs accept multiple carets and
  selections for copying. Edits are refused as today and leave the set
  unchanged.
- **Limits.** Existing size and resource limits apply to the edit as a whole.
  An edit that exceeds one fails as a whole.

### A. Clipboard

- **Copy.** The non-empty selections are copied top to bottom, joined with the
  line ending Enter would insert. No line ending follows the last one. Bare
  carets contribute nothing. When every selection is empty, Copy reports
  `No selection`, as today. The remote-copy limit applies to the joined text.
- **Cut.** Copies as above, then deletes the non-empty selections in one edit.
  Bare carets stay where they are. A failed cut keeps the text, the selection
  set and the previous clipboard, as today.
- **Paste.** Applies to internal paste, the desktop clipboard and terminal
  paste. Split the pasted text into lines at LF or CRLF, ignoring one final
  line ending. With more than one selection and exactly as many lines as
  selections, the i-th selection receives the i-th line without its line
  ending. In every other case each selection receives the whole text, with
  line endings converted to the document's, as today.
- A queued Cut or desktop-clipboard paste is bound to the selection set it was
  issued for. If the set, document or revision has changed when it runs, it is
  cancelled, as a changed single selection cancels it today.

### A. Display

- **Selections.** Every non-empty selection uses the existing selection
  colors. Syntax colors are suppressed inside each, as today.
- **Primary caret.** The terminal cursor, under the existing rules for when it
  is shown.
- **Other carets (P5).** The cell at the caret is drawn in reverse video: the
  cell the terminal cursor would occupy, which is the blank cell after the
  last character for a caret at the end of a line. For a selection whose caret
  is at its start, that one cell shows reverse video instead of the selection
  color. A caret scrolled out of the text columns is not drawn, and nothing is
  ever drawn in the line-number gutter.
- **Status row (P6).** With more than one selection the cursor field reads
  `Ln 12, Col 8 · 3 carets`, using the primary's position. It keeps its place
  and priority among the document fields. If that text does not fit, the plain
  `Ln 12, Col 8` is tried before the field is dropped.
- **Line numbers.** The bold number, and the zero point of Relative numbering,
  follow the primary's line only.
- **Reveal.** Every action that changes the set reveals the primary with the
  existing reveal rules. A click never scrolled before and adding a caret
  still does not; removing the primary by a click reveals the selection that
  takes over, which may be off screen. Other carets may be off screen; the
  status count is the reminder that they exist.

### A. Returning to one caret

| Action | Result |
| --- | --- |
| Escape (P4) | Keeps its existing order of cancelling work first. Then, with several selections, it drops all but the primary, which keeps its selection. With one selection it clears it, as today. |
| Plain click, drag, double-click, triple-click, line-number click | One selection, as in `0.3.1`. |
| Select All | One selection over the whole document. |
| Go To | Drops the others, then moves the primary. Relative targets count from the primary. |
| Find Next, Find Previous, opening a Find result | Drops the others. The search starts from the primary and selects the match, as today. |
| Replace Next, Replace All | Drops the others, then behaves as today. |
| Switching tabs or sessions in the same window | Each tab keeps its set. |
| Quit and relaunch, recovery, moving a tab to another session (P9) | Only the primary is saved and restored. |
| The text changes from outside (P10) | External refresh or reload, a remote poll, and retained-history trimming drop the extra carets. The primary then follows the existing rule for that change. |
| A live tab grows | Appended text keeps every caret. Follow's "caret at the end keeps following" rule applies to the primary. |

### B. Select next occurrence

Command `editor.select_next_occurrence`, **Select next occurrence**, Ctrl+D.
It accepts key repeat.

**Whole-word mode.** The selection set carries a flag. It is set when an
occurrence command expands a bare caret to a word, and cleared by every other
change to the set: movement, pointer input, edits, Undo, Redo, Escape and the
actions in the table above.

**Step 1 — expand.** If any selection is a bare caret, the press expands each
bare caret to the [word](#words) it is inside or touching and searches
nothing: the word that contains or starts at the caret, or else the word that
ends at it. A caret with no word character on either side stays as it is. If
at least one caret expanded, whole-word mode is set.

If no caret expanded, the bare carets left are ones with no word. They do not
hold up the search: when the primary is a selection, the press continues with
Step 2. When the primary is itself a bare caret with no word, the set is
unchanged and the status row shows `No word at caret`. *(Amended after review:
as first written, one caret with no word made every later press report
`No word at caret`.)*

**Step 2 — add.** Otherwise the *needle* is the primary's text.

- Matching is exact: the same bytes, case-sensitive, never starting or ending
  between the CR and LF of a CRLF pair. In whole-word mode the match must also
  satisfy Find's Whole word rule (P7). A needle may span lines.
- The search runs forward from the primary's end to the end of the document,
  then from the start up to the primary. It takes the first match that shares
  no byte with an existing selection.
- The match is added with its anchor at the start and its caret at the end, so
  Shift+Right extends it. It becomes primary and is scrolled into view with
  context rows, as Go To does in `0.3.1`.
- Other selections need not equal the needle. They are kept.

| Outcome | Status row |
| --- | --- |
| Added without wrapping | No message. |
| Added after wrapping past the end | `Wrapped to the top` |
| No match left | `No more occurrences` |
| The needle is longer than Find's 4,096-byte field limit | `Selection too long to match (4,096 bytes)` |
| Limit reached | `Caret limit reached (1,000)` |

**Scan.** The scan reads the open document's current text, including unsaved
edits, in bounded chunks on the editor worker. Escape cancels a scan in
progress and leaves the set unchanged. Input queued behind a scan applies
after it, in order, to the resulting set.

### B. Skip occurrence

Command `editor.skip_occurrence`, **Skip occurrence**, Ctrl+E. It accepts key
repeat.

- With a bare caret in the set it behaves exactly as Step 1.
- Otherwise it finds the next occurrence as Step 2 would. When one is found,
  the primary selection is removed and the match is added as the new primary.
  With one selection this moves it to the next occurrence.
- When none is found, nothing changes and the status row shows
  `No more occurrences`.
- A skipped occurrence is not remembered. A later search that wraps can select
  it again, as in Sublime.

### B. Select all occurrences

Command `editor.select_all_occurrences`, **Select all occurrences**, Ctrl+L.

- With a bare primary caret, it first expands every bare caret as Step 1 and
  continues in the same press. If the primary has no word, it stops with
  `No word at caret`.
- The needle and matching rules are those of Step 2. The scan runs from the
  start of the document and takes each match that overlaps neither the primary
  nor a match already taken.
- When other occurrences are found, the result replaces the set: the primary,
  which stays primary, plus every match taken. When none is found, the other
  selections are left as they are. The view does not move. *(Amended after
  review: as first written, a press that found nothing still dropped the
  other selections.)*
- More than 1,000 selections in the result: nothing changes, and the status
  row shows `More than 1,000 occurrences; use Find & Replace`. The scan stops
  as soon as the limit is passed.

| Outcome | Status row |
| --- | --- |
| Others found | `N occurrences selected`, counting the primary |
| None found | `No other occurrences` |

### C. Occurrence hints

Requested by the user on 2026-12-21. The drawing and cost rules below are
fixed by what a terminal and ede's storage allow. The user chose Sublime's
"exactly one word" condition on 2026-12-21.

**Evaluation of the request.**

- The idea is sound. Sublime outlines the other occurrences of a selected word
  and VS Code tints them. It answers "what will Ctrl+D take next" before the
  key is pressed.
- A dotted box cannot be drawn. A terminal cell has no border, and box-drawing
  characters would need cells of their own.
- A dotted underline exists only as a terminal extension (SGR `4:4`). macOS
  Terminal lacks it, tmux needs extra configuration to pass it, and ratatui
  `0.30` cannot express it. A plain underline (SGR 4) works everywhere,
  including without color, and nothing else in the document area uses it.
- Marking every occurrence in a large file would mean scanning the whole
  document on each selection change. Find already avoids that by decorating
  only the visible rows, up to 256 ranges, and the hints can reuse that scan.
- Knowing the next occurrence in general needs the same scan Ctrl+D runs,
  which can cross the whole document. It is cheap only when the next
  occurrence is on screen.
- Marking occurrences of every selection is noisy for trivial ones. Selecting
  one space or the letter `e` would underline most of the screen.

**What Sublime does.** Checked on 2026-12-21 against the Sublime forum and by
the user in Sublime.

- Sublime's `match_selection` setting highlights other occurrences only when
  the selection is a word. Its developers limited it to words on purpose, to
  cut false positives, and a selection of several words is not highlighted
  ([forum thread](https://forum.sublimetext.com/t/match-selection-of-a-few-words/54024)).
- Ctrl+D in Sublime works on any selection, a single space included. This is
  the user's own observation and matches [Step 2](#b-select-next-occurrence).
- Sublime's highlight marks whole-word matches only, while its Ctrl+D from a
  user-made selection also takes the text inside longer words. The user
  tested this on 2026-12-21: with `Tab` selected, `AllTab` was not
  highlighted, and Ctrl+D then selected the `Tab` inside it.

**When.** Hints show when all of these hold:

- every selection is non-empty and all hold the same text;
- the text is on one line and at most 200 bytes;
- the text is exactly one [word](#words): only word characters, with no word
  character directly before or after it where it stands.

So `foo`, `file_name` and `x2` get hints when selected whole. A space,
punctuation, `foo bar`, `foo.bar`, `my-file` and `oo` inside `foo` get none.
The occurrence commands do not depend on hints and work on any non-empty
selection.

**What.** Each occurrence in the visible rows that is not selected is
underlined. Its colors do not change. Hints mark whole-word occurrences only,
as Sublime does (approved 2026-12-21). Ctrl+D from a selection the user made
can therefore select an occurrence inside a longer word that showed no hint,
such as the `Tab` in `AllTab`.

**Next.** The occurrence the next Ctrl+D would select is also bold, when it
is an underlined occurrence in the visible rows after the primary. When the
next one is off screen, would be reached by wrapping, or is inside a longer
word and so not underlined, no occurrence is bold.

**Selected.** Selected occurrences keep the normal selection colors.

**Find.** Find's background highlights are separate and can show together
with the underlines.

**Cost.** One literal scan of the visible rows per layout while hints show,
capped at 256 ranges. The whole document is never scanned.

**Setting.** **Settings → Editor → Highlight occurrences**, on by default,
saved as `[editor] occurrence_hints = false` when off.

**Order.** Hints depend only on the selection set and the existing
visible-row scan. They are built last and can move to a later release without
affecting A or B.

### Settings and shortcuts

**Config.** Two keys under `[editor]`:

```toml
[editor]
add_caret_click = "ctrl"       # "ctrl" | "ctrl+alt" | "alt" | "off"
occurrence_hints = true        # true | false
```

- Click values are matched without regard to case. Anything else is rejected
  with `editor.add_caret_click: expected ctrl, ctrl+alt, alt or off`. A hints
  value that is not a boolean is rejected like the other `[editor]` flags.
- ede writes a key only when it differs from the default and removes it when
  it returns to the default, as `0.3.1` does for the line-number keys.

**Settings rows.** Settings → Editor gains a `Multiple carets` group after
`Line numbers`, holding **Add-caret click** with its four values and the
**Highlight occurrences** toggle. Enter or Space steps to the next value. The
rows save, reload and restore defaults like the other Editor rows.

**Commands.**

| Context | ID | Label | Default |
| --- | --- | --- | --- |
| `editor` | `select_next_occurrence` | Select next occurrence | Ctrl+D |
| `editor` | `skip_occurrence` | Skip occurrence | Ctrl+E |
| `editor` | `select_all_occurrences` | Select all occurrences | Ctrl+L |
| `global` | `focus_folder_panel` | Focus Folder Panel | Ctrl+T (was Ctrl+E) |

- All three new commands appear in **Menu → Edit** after **Select all**, in
  Help, and in Settings → Keyboard Shortcuts.
- They run only while the document has focus and is ready. In read-only tabs
  they work, because they only select.
- This supersedes the Ctrl+E row of the keyboard table in the
  [Folders overview](../features/003_folders/overview.md#keyboard).

**Key compatibility (P12).**

- A keybindings file that already gives Ctrl+D, Ctrl+E, Ctrl+L or Ctrl+T to
  another command keeps loading. The new default on that chord steps aside and
  the command is left without a key, as the folder defaults step aside in
  `0.3.0`.
- A file that sets `global.focus_folder_panel` to Ctrl+E explicitly keeps it
  there, and Skip occurrence has no key.
- A user with no override gets Ctrl+T for the panel and Ctrl+E for Skip. The
  README's shortcut tables and folder section say so.
- `0.3.1` and older reject a `config.toml` or keybindings file that holds the
  new keys or command IDs and fall back to defaults with a warning. `0.3.1`
  accepted the same trade-off for its keys.

## Scope and constraints

- One tab's document only. No selection spans tabs, sessions or folder files.
- Application code and tests in Rust. No new dependencies are expected.
- The storage format and its write path are unchanged. A multi-caret edit
  uses the existing staged transaction, which already takes sorted ranges
  that do not overlap. Two cost fixes were needed to make it usable, found by
  the latency check (L1); neither changes what is stored or read:
  - a read that spans many pieces walks the piece tree once, in order,
    instead of descending from the root for every piece;
  - a leaf splice no longer recounts the lines of pieces the edit does not
    cut.
- The session catalog and recovery formats are unchanged (P9).
- Memory stays bounded: the selection limit bounds the set, and no command
  keeps a list of all matches in a document.
- The README is updated for the controls table, mouse section, folder
  shortcut, configuration keys, command table and the per-terminal advice.
  It stays self-contained and does not link to this spec.

## Acceptance criteria

Each criterion is checked by a focused test written first, unless marked
*live*.

- **A1. Add and remove.** With the default setting, Ctrl+click adds a bare
  caret at the clicked boundary and makes it primary. The same click on a bare
  caret, or inside a selection, removes it, and does nothing to the last one.
  A click against a changed view is ignored with the existing message. Add
  clicks never start or continue a multi-click. A click delivered as two
  presses and one release adds exactly one caret.
- **A2. Setting.** Each value of `add_caret_click` gives the row of the
  [setting table](#a-pointer). With `Ctrl`, Shift-click and Alt-click in
  text and on line numbers behave as in `0.3.1`. The value parses, is rejected
  when invalid with the stated message, saves only when non-default, reloads,
  and restores defaults. Saves preserve unrelated TOML and comments.
- **A3. Movement.** For every command in the
  [movement table](#a-movement), with and without Shift:
  - each caret lands where a single caret at that position would;
  - a caret crosses line ends and stays at the document's start or end;
  - each caret keeps its own preferred column over repeated Up and Down
    across a shorter line;
  - Left and Right collapse each non-empty selection to its start or end.

  A cancelled or failed read moves no caret.
- **A4. Merging.** Carets that meet merge under the three rules, touching
  non-empty selections stay separate, and the merged selection's extent,
  caret side and primary flag are as specified. Ctrl+Home leaves one caret.
- **A5. Editing.** With carets on several lines, including two on one line and
  one at each end of the document:
  - typed text, Tab and Enter appear at every caret, and Enter uses CRLF in a
    CRLF document;
  - Backspace and Delete remove a grapheme or the selection at each, treat
    CRLF as one unit, and do nothing at the document's edges;
  - the carets afterwards are where specified;
  - the document has exactly one new undo step. Undo restores the text and
    the full set; Redo restores the set after the edit.

  A model test applies random multi-caret edit sequences and compares the text
  and carets with a simple in-memory model.
- **A6. Atomic failure.** An injected storage failure during a multi-caret
  insert, paste and cut leaves the text, the selection set, the undo history
  and (for cut) the previous clipboard unchanged. A read-only tab refuses each
  edit and keeps its set.
- **A7. Clipboard.** Copy joins non-empty selections in document order with
  the document's line ending and no trailing one; all-empty reports
  `No selection`. Cut removes exactly those selections in one undo step. Paste
  distributes N lines over N selections, with and without one trailing line
  ending and with CRLF input, and otherwise inserts the whole text at each.
  A queued cut or desktop paste whose selection set changed is cancelled.
  *Guard check:* in an isolated copy, making that comparison ignore the
  non-primary selections must fail the intended assertion.
- **A8. Display.** Rendered buffers show:
  - the selection style on every selection;
  - reverse video on each non-primary caret's cell, including at a line end
    and at the start of a backward selection;
  - nothing in the gutter, and no caret for one scrolled out of the columns;
  - the terminal cursor on the primary;
  - `· N carets` in the status row, and its fallback when narrow;
  - the bold and relative line numbers following the primary.
- **A9. Live delivery.** *Live.* On macOS Terminal, iTerm2, Ptyxis on Ubuntu,
  Windows Terminal with WSL, xterm, and tmux inside one of them, record for
  Ctrl+Alt+click, Alt+click and Ctrl+click whether the click reaches ede, and
  for Ctrl+D, Ctrl+E, Ctrl+L and Ctrl+T whether the key does. Update the
  [delivery table](#terminal-delivery) and the README advice from the results.
- **A10. One caret again.** Each row of the
  [table](#a-returning-to-one-caret) holds, including: Escape in two steps; a
  relaunch restoring only the primary from an unchanged catalog format; an
  external refresh dropping the extras; a growing Follow tab keeping them; and
  each tab keeping its own set across a tab switch.
- **B1. Expand.** From a bare caret inside, at the start of and at the end of
  a word, the first Ctrl+D selects that word and nothing else. In
  `my-file_name` a caret in `file` selects `file_name`, and in `_private` it
  selects `_private`. A caret between two spaces reports `No word at caret`.
  With several bare carets each expands to its own word.
- **B2. Add.** Repeated presses add occurrences in document order after the
  primary, wrap with `Wrapped to the top`, and end with
  `No more occurrences`, leaving the set unchanged. Each new occurrence is
  primary and visible. Cases covered:
  - whole-word mode skips `foobar` and `foo_bar` when the word is `foo` and
    takes the `foo` in `foo-bar`; a user-made selection of `foo` matches in
    all three;
  - a different letter case never matches;
  - a needle spanning two lines matches, and a match never splits a CRLF;
  - adjacent occurrences (`aaaa`, needle `aa`) are both selected and stay
    separate;
  - a candidate overlapping an existing selection is passed over;
  - a 4,097-byte needle and a full set give their messages.
- **B3. Edit the occurrences.** After selecting three occurrences, Left gives
  three carets at their starts and Right at their ends; typing replaces all
  three in one undo step.
- **B4. Skip.** Ctrl+E replaces the primary with the next occurrence, moves a
  single selection to the next occurrence, reports `No more occurrences`
  without change when there is none, and expands from a bare caret.
- **B5. Select all.** Ctrl+L selects every occurrence from a bare caret (whole
  word) and from a selection (anywhere), keeps the primary and the view, and
  reports the count or `No other occurrences`. With 1,001 occurrences nothing
  changes and the limit message shows.
- **B6. Ordering and cancellation.** A test holds a Ctrl+D scan at a gate,
  queues a typed character behind it, and releases the gate: the character is
  inserted at every selection, including the new one. A second test cancels
  the held scan with Escape: the set is unchanged and the character queued
  after the cancel is inserted at the original selections.
- **B7. Shortcuts.** The four defaults in the
  [command table](#settings-and-shortcuts) dispatch as listed; Ctrl+E no
  longer focuses the folder panel and Ctrl+T does, from the document and from
  the panel. The compatibility rules hold for a file that binds each of the
  four chords elsewhere and for an explicit Ctrl+E panel binding. Menu → Edit,
  Help and Keyboard Shortcuts list the commands.
- **B8. Large documents.** On a document larger than the scan chunk, with the
  only other occurrence at the far end and at the far start, Ctrl+D finds it.
  Resident memory during Ctrl+L on a document with 1,000 occurrences stays
  within the existing search reservation.
- **L1. Latency.** Record p50 and p95 on CI for one typed character and one
  line move at 1, 100 and 1,000 carets in a 1 MiB document, with an optimized
  build. The one-caret figures must not regress against `0.3.1`. Budgets, set
  from the first measurements ([O4](#open-questions)): p95 under 150 ms to
  type and 100 ms to move at 100 carets, and under 1,000 ms to type and
  500 ms to move at 1,000 carets.
- **C1. When.** Hints appear for one selected word (`foo`, `file_name`) and
  for a Ctrl+D set of the same word, and for none of: a bare caret, a space,
  punctuation alone, part of a word, two words, `my-file`, a word over 200
  bytes, or selections with different text. Ctrl+D still adds the next
  occurrence in each of those cases that has a selection.
- **C2. What.** The unselected visible occurrences are underlined and keep
  their colors, always under whole-word matching: with `Tab` selected,
  `Tab` is underlined and the `Tab` in `AllTab` is not, in both matching
  modes. Only a visible, underlined next occurrence after the primary is
  bold. Selected occurrences show the selection colors, and Find's highlights
  show alongside.
- **C3. Cost and setting.** No read goes beyond the visible rows' text, and at
  most 256 ranges are kept. `occurrence_hints = false` and the Settings row
  turn hints off; the key parses, saves only when off, and reloads.
- **R1. Regression.** The existing suite passes. With one selection, every
  pointer, movement, editing, clipboard, Undo, Find and Go To behavior is
  unchanged from `0.3.1`, apart from the Ctrl+E and Ctrl+T change.

## Implementation research

Checked against `main` at `ec2f135` (`0.3.1`).

| Area | Finding and consequence |
| --- | --- |
| [`src/text.rs`](../../src/text.rs) `Position`, `View`, `ViewRequest` | `Position` is a `Copy` pair used by layout, undo, clipboard, refresh, search and recovery. The set needs its own type that holds the primary `Position` plus the others, so single-caret call sites keep working. `View::cursor` is one cell; the view must also carry the visible cells of the other carets. |
| [`src/editor.rs`](../../src/editor.rs) `replace_authorized`, `reconcile_edit` | Every edit is one range. `Replacement::Newline` and `Paste` already stage a transaction and learn the inserted length from `replace_counted`; multi-caret edits stage one record per selection in ascending order. New caret `i` is its range start, plus its inserted length, plus the net growth of the earlier ranges. |
| [`src/document/transaction.rs`](../../src/document/transaction.rs) | `StagedTransaction` accepts ascending ranges and rejects only `start < last_end`, so touching ranges are valid. Nothing is applied until `Apply`, which gives atomicity and a single history entry. No storage change is needed. |
| [`src/editor.rs`](../../src/editor.rs) `movement`, `TabState::preferred` | Movement reads one position and one preferred column. It becomes a loop over the set with a preferred column per selection, committing only when every caret resolved. |
| `undo_views`, `redo_views` in [`src/editor/session.rs`](../../src/editor/session.rs) | Undo entries hold a `(Position, Position)` pair. They must hold the set before and after. Replace All and refresh push entries too. |
| [`src/editor/clipboard.rs`](../../src/editor/clipboard.rs) | `Target` binds a delayed cut or paste to one `Position`. It must compare the whole set (A7's guard). `stage_selection` copies one range into a spool; multi-copy appends each range and the separator. |
| [`src/app.rs`](../../src/app.rs) mouse handling, `Action::Hit` | `extend` is `Shift` or exactly `Alt`. The add-caret modifier comes from settings and travels on `Hit` as a third mode. `EditorClicks` counts unmodified clicks only, which already keeps add clicks out. [`src/app/line_numbers.rs`](../../src/app/line_numbers.rs) and `hit` in `src/app.rs` handle gutter presses. |
| [`src/ui.rs`](../../src/ui.rs) document rendering | Selection painting, `render_run` and `paint_syntax` take one range. They need an ordered list with a search per glyph. Other carets are painted after text and search decorations. The status field comes from `format_cursor_position` in `src/app.rs`. |
| [`src/search.rs`](../../src/search.rs) | `Query { match_case: true, whole_word }` gives exact and whole-word literal matching with CRLF safety, bounded chunks and cancellation, and `FIELD_BYTES` is the 4,096-byte needle limit. The occurrence commands scan from an offset and filter matches that overlap the set. |
| [`src/editor/search.rs`](../../src/editor/search.rs) decorations | Find keeps at most 256 ranges for the visible rows, keyed by tab, revision and viewport. The hints (C) reuse that scan with a second range list. |
| [`src/settings/keys.rs`](../../src/settings/keys.rs), [`src/command.rs`](../../src/command.rs) | `revalidate` rejects a file whose chord collides with another command's default. `apply_folder_defaults` already makes the Ctrl+B and Ctrl+E defaults yield to overrides; the same treatment covers the three new editor defaults and Ctrl+T. New commands also need `repeatable` (D and E), IDs, labels and menu entries in [`src/app/menu.rs`](../../src/app/menu.rs). |
| [`src/settings/values.rs`](../../src/settings/values.rs), [`src/settings/file.rs`](../../src/settings/file.rs), [`src/app/settings_ui.rs`](../../src/app/settings_ui.rs) | `LineNumberStyle` in `0.3.1` is the pattern for an enumerated `[editor]` key written only when non-default, with a Settings row that steps through its values. |
| [`src/editor/streams.rs`](../../src/editor/streams.rs), [`src/editor/refresh.rs`](../../src/editor/refresh.rs), [`src/editor/recovery.rs`](../../src/editor/recovery.rs), [`src/editor/shared.rs`](../../src/editor/shared.rs) | These map or persist the single `Position`. They keep doing so for the primary; refresh and trimming drop the extras (P10), and persistence writes the primary only (P9). |

### Suggested order of work

Each step is test-first and leaves the suite passing.

1. Selection-set type, merging, rendering of several selections and carets,
   status field. No way to create a second selection yet except in tests.
2. Movement for every command.
3. Editing, Undo and Redo, clipboard, the guard check.
4. Add-caret click, its setting and Settings row.
5. Occurrence commands, shortcuts, the Ctrl+E to Ctrl+T move and key
   compatibility.
6. Occurrence hints.
7. README, latency record, live terminal checks, independent review.

## Open questions

None. O4, the latency budget, was settled by measurement: the 1,000-caret
limit (P3) stays, with the budgets in L1. At the limit one keystroke takes
about 0.13 s on the development machine, so typing there is noticeably slow;
at 100 carets it takes about 10 ms. Most of the remaining cost is the storage
tree, which applies one splice per caret. Applying a transaction's edits in a
single tree pass would cut it further and is left for later work.

## Out of scope

- Adding a selection by dragging, double-clicking or triple-clicking with the
  add-caret modifier, or by an add-caret click on a line number. The author
  raised these; the user did not ask for them.
- Keyboard commands that add a caret on the line above or below. Also raised
  by the author and not requested.
- Column (box) selection.
- Selections across tabs, sessions or folder files.
- Dotted, dashed or colored underlines for hints.
- Two-key shortcut sequences such as Sublime's Ctrl+K, Ctrl+D.
- Undo of selection changes alone (Sublime's soft undo).
- Saving more than the primary caret across relaunch.
- Changing which end Up and Down move from for a single selection.

## Validation record

Independent review, CI and the final version are recorded below.

**How the tests came about.** The tests were written with the code they
check, not all before it. Each new test was first run against the
implementation and its failures examined:

- Four expectations in the editor tests and three steps in the terminal
  tests were wrong when first written (arithmetic on offsets, a file named
  `carets.txt` matching the status text, Escape sent glued to another key,
  a save not yet acknowledged). They were corrected to what this spec says;
  no expectation was changed to accept behavior the spec does not describe.
- The latency check failed first: one keystroke at 1,000 carets took about
  1.5 s in an optimized build. Profiling led to the two storage cost fixes
  listed under [Scope and constraints](#scope-and-constraints).
- Tests that encoded superseded behavior were updated to the approved
  behavior: Focus Folder Panel on Ctrl+T instead of Ctrl+E (unit and terminal
  tests), the Settings row list and one row-navigation step (two new rows),
  and the README shortcut catalog.

**Checks by criterion.** All pass at this revision on Linux.

| Criterion | Checks |
| --- | --- |
| A1 | `add_caret_click_adds_and_removes`, `add_caret_click_stops_at_the_limit`, `the_configured_click_adds_a_caret` (repeated press, drag, release, multi-click, line number), terminal `ctrl_click_adds_carets_that_edit_together` |
| A2 | `the_configured_click_adds_a_caret` (all four values), `multi_caret_settings_parse_and_save_minimally`, `multiple_caret_rows_step_with_minimal_overrides`, `sections_and_general_rows_follow_the_documented_order` |
| A3 | `every_caret_moves_as_a_single_caret_would` (each movement, with and without Shift, against a single-caret oracle), `each_caret_keeps_its_own_preferred_column`, `a_failed_movement_moves_no_caret` |
| A4 | `selections_merge_only_when_they_meet`, `selections_report_containment_and_overlap`, `plain_gestures_leave_one_selection_and_extending_ones_keep_the_rest` |
| A5 | `typing_acts_at_every_caret_in_one_undo_step`, `backspace_and_delete_act_at_every_caret`, `random_multi_caret_edits_match_a_model` |
| A6 | `a_failed_multi_caret_edit_changes_nothing` (injected write failure for insert, paste and cut; invalid paste; read-only) |
| A7 | `copy_and_cut_join_the_selections`, `paste_distributes_lines_or_repeats_the_text`, `a_clipboard_target_covers_every_selection` |
| A8 | `other_selections_carets_and_hints_are_painted`, `the_caret_count_yields_to_the_plain_position`, `a_caret_outside_the_columns_has_no_cell`, terminal test above |
| A9 | Pending: live checks, see below |
| A10 | `single_caret_actions_drop_the_other_selections`, `find_and_replace_work_from_one_selection`, `tabs_keep_their_own_selections`, `refresh_drops_the_other_carets_and_undo_restores_them`, `a_growing_live_tab_keeps_every_caret`, `a_relaunch_restores_only_the_primary_selection` |
| B1 | `select_next_expands_bare_carets_to_words` |
| B2 | `select_next_adds_occurrences_and_wraps`, `select_next_handles_edge_needles` |
| B3 | `selected_occurrences_edit_together` |
| B4 | `skip_replaces_the_primary_with_the_next_occurrence` |
| B5 | `select_all_occurrences_takes_every_match` |
| B6 | `input_queued_behind_a_scan_applies_to_its_result`: a storage fault hook queues the typed character, and in the second case cancels, from inside the scan's first read |
| B7 | `occurrence_defaults_dispatch_and_yield_to_existing_shortcuts`, `folder_defaults_yield_to_existing_shortcuts`, `documented_default_catalog_matches_dispatch`, terminal `ctrl_d_selects_occurrences_that_are_replaced_together` (Menu → Edit) |
| B8 | `select_next_finds_a_distant_occurrence`. Memory during Select all was not measured: the scan holds the existing search reservation and keeps at most 1,000 ranges |
| C1 | `hints_show_only_for_one_selected_word` |
| C2 | `hints_mark_whole_words_and_the_next_occurrence`, terminal `a_selected_word_underlines_its_other_occurrences` |
| C3 | `hints_stay_within_the_view_and_follow_the_setting`, `the_hints_setting_applies_immediately`, the settings tests under A2 |
| L1 | `a_thousand_carets_type_and_move_within_budget`, run by CI with the release test binary |
| R1 | The full suite; storage reads and splices also by `fragmented_reads_match_a_contiguous_copy` |

**Guard check (A7).** In an isolated copy of the branch, `clipboard_target`
was changed to leave the other selections out of the target. The test
`a_clipboard_target_covers_every_selection` then failed at its first
assertion, that a target taken with one set differs from the target of a set
with the same primary and a different other selection.

**Latency (L1).** Release build, Linux x86-64 container, 1 MiB document.

| Carets | Type p50 / p95 (ms) | Move p50 / p95 (ms) |
| --- | --- | --- |
| 1 on `main` at `ec2f135` (`0.3.1`) | 4.99 / 5.61 | 2.70 / 5.10 |
| 1 | 4.73 / 5.49 | 2.52 / 2.67 |
| 100 | 10.50 / 12.18 | 6.63 / 7.99 |
| 1,000 | 134.28 / 207.40 | 68.18 / 73.60 |

Before the two storage cost fixes the 1,000-caret figures were 1,562 / 2,124
ms to type and 157 / 255 ms to move.

CI on the first pushed revision (`9a65042`, Ubuntu runner) measured, in the
same order, 4.70 / 4.88 and 2.58 / 2.65 at 1 caret, 16.02 / 19.78 and 10.69 /
12.55 at 100, and 196.23 / 302.41 and 99.36 / 119.79 at 1,000. The p95 at
1,000 carets is the worst of 20 samples and varies between runs; the
independent reviewer's run gave 317.9 ms to type.

**Independent review.** A separate reviewer read `REVIEW.md` and reviewed
`9a65042` against this spec. It found no way to lose, duplicate or misplace
text and no behavior contradicting the spec, and verified the guard check
above. Its findings and what was done:

| Finding | Action |
| --- | --- |
| Places that drop the other carets when text is replaced had no test that would notice their removal: the saved-version reopen, the shared-tab reload, Replace All and a Find result in another tab, a remote poll, the line jump, and Undo without recorded selections | Tests added or extended for each. In an isolated copy each guard was disabled in turn and its test then failed: `saved_version_refreshes_in_place`, `peer_refresh_waits_for_pending_input`, `checks_replace_changed_text_and_keep_unchanged_text`, `search_into_another_tab_drops_its_other_carets` (both guards), `line_jumps_and_unrecorded_undo_keep_one_selection` (both guards) |
| The same drop when a restored view is installed and when a live capture shrinks | Left as defensive code without a test: a restored tab is new and has no other carets, and no path was found where a live capture shrinks |
| One caret with no word stalled Ctrl+D for the whole set | Behavior amended in [Step 1](#b-select-next-occurrence); `a_caret_without_a_word_does_not_stall_the_search` |
| Ctrl+L that found nothing dropped unrelated selections | Behavior amended in [Select all](#b-select-all-occurrences); `select_all_without_another_occurrence_keeps_the_selections` |
| Removing the primary by a click did not reveal the selection that took over | Fixed; `removing_the_primary_reveals_the_new_one`, also checked by disabling the reveal |
| A release that is never reported made the next add-caret click be ignored | The repeated-press guard is now keyed by cell; `the_configured_click_adds_a_caret` |
| The hint scan took the full search reservation on every layout | It now takes none, as it reads at most 1 MiB of visible text |
| The model test covered only bare carets; the failed-movement test failed on the first read | `random_multi_caret_edits_match_a_model` now includes selections in both directions; `a_failed_movement_moves_no_caret` fails each read in turn and checks the carets are all unmoved or all moved |
| The latency record understated run-to-run variation at 1,000 carets | CI and reviewer figures recorded above |

The reviewer then inspected the fixes at `e6c2519`. It repeated the guard
checks, with each disabled guard failing exactly the test named above, and
agreed with the two amendments and with leaving the two defensive drops
untested. It found one new issue: the reveal added for a removed primary ran
for every add-caret click, so a click that added a caret outside the columns,
or was refused at the limit, scrolled the view. The reveal now runs only when
the primary was removed, and `removing_the_primary_reveals_the_new_one` checks
that adding a caret, removing another caret and a refused click do not
scroll.

**CI.** All four jobs (Ubuntu, macOS, coverage, macOS tmux) passed on
`9a65042`, `e6c2519` and `1c147dd`, the last development revision. Three
failures in between were each in an existing test that this change does not
touch:

- `629a543`, coverage job: a tmux test failed with `Text file busy`. Fixed in
  the test fixture; see
  [its defect spec](../defects/tmux_wrapper_text_file_busy.md).
- `da3c92a`, Ubuntu job: the folder-search cancel test missed an early
  Escape. Fixed in the test; see
  [its defect spec](../defects/folder_search_cancel_message_race.md).
- `629a543`, macOS job: `zero_and_tiny_terminal_sizes_keep_the_editor_running`
  timed out; ede produced no output for 30 s after a one-row resize. It
  passed on the two macOS runs before and the two after. Not reproduced (72
  loaded runs on Linux pass; no macOS machine was available) and not
  explained. The resize code (`src/ingress.rs`, `src/runtime.rs`,
  `src/terminal.rs`) is unchanged by this branch.

**Final version.** `main` was rechecked at `ec2f135` with version `0.3.1`.
The branch uses `0.3.2` in both `Cargo.toml` and `Cargo.lock`, set after the
review fixes and a green CI on `1c147dd`, as the user directed.

**Suite.** `cargo fmt --check`, `cargo clippy --workspace --all-targets
--locked -- -D warnings` and `cargo test --workspace --locked` with
`ulimit -Sn 256` pass: 999 unit tests, 193 terminal tests, and the cli,
document, highlighting, prepared-edit and search suites. Baseline on `main`
at `ec2f135` was 953 unit and 189 terminal tests.

**Environments.** Linux x86-64 container, Rust 1.100.0. macOS and the tmux
and X11 suites run in CI only.

**Implementation notes.**

- Hints are skipped when the visible rows hold more than 1 MiB of text, so a
  few very long lines cannot make every layout scan megabytes.
- A successful occurrence command sets the status to `Ready` where this spec
  says "no message", so an older message does not linger.

**Limitations and pending checks.**

- A9: no live terminal check has run in ede itself. The user's raw-protocol
  test showed what macOS Terminal, their Ubuntu terminal and iTerm2 send.
- Terminal delivery in Windows Terminal, kitty, xterm and tmux is from
  documentation only.

**Earlier evidence.**

- **Design review, 2026-12-21.** Read against `enhance/line_numbers` at
  `2cdf57e` and rechecked on `main` at `ec2f135` after the `0.3.1` merge; the
  source files are identical between the two.
- **Terminal delivery.** The user ran the raw-protocol test on 2026-12-21:
  Ctrl+Alt+click arrives in macOS Terminal (two presses, one release) and in
  the user's Ubuntu terminal, and not in iTerm2. The user then reported that
  Ctrl+click arrives in all three, with iTerm2's **Ctrl-click reported to
  apps** enabled, and Ctrl+click became the default.
- **Sublime comparison.** From the forum thread cited in
  [C](#c-occurrence-hints) and the user's own test in Sublime on 2026-12-21.
