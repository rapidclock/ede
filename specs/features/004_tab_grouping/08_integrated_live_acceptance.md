# 08 — Integrated live acceptance

Stage version `0.4.0-dev.8`, then `0.4.0` at finalization. Base
`feat/tab-grouping` with stages 01–07 merged. Implementation branch
`stage/tab_grouping_acceptance` when authorized.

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
| A4 | Collapse and expand by clicking chips. Collapse the active tab's group with and without another visible tab; reach the empty screen; recover with Open File, New Scratch and the Tabs pane. F7 and F8 over collapsed groups. |
| A5 | Every route that activates a tab in a collapsed group: Tabs pane, folder panel, Open of an open file, a search result, Find Next wrapping into another tab. |
| A6 | Tabs pane, Multi Select off: each row type's buttons, Details, Enter and double-click, Rename Group, Ungroup All, Close Group, Unpin All, Close Pinned. At full height, at 24 rows and at 40×8. |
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

None yet.

## Decisions

None yet. Decisions taken during acceptance are recorded here and listed
under the overview's Amendments.

## Validation record

Pending. The stage is a design draft.
