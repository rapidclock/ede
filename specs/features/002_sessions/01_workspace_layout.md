# 01 — Workspace layout

Final stage version `0.2.0-stage1`. Base `feat/sessions`. Implementation branch
`stage/sessions_workspace_layout` when authorized.

## Outcome

The editor has a thin rule below its tab headings and header buttons and a
matching rule above the status line. Settings opens through **Menu**. Both
dividers and the complete editing surface fit at 40×8.

## Behavior and geometry

- Keep tab headings and close targets on the left of the top row and **Tabs**,
  **Menu**, **Quit** on the right. The [next stage](02_session_lifecycle_and_restoration.md)
  places **Sessions** before **Tabs**, using the same geometry and without a
  placeholder control in this stage. At compact widths, reduce adjacent
  button gaps to one cell if needed and clip the active heading before removing
  its close target. Keep the surviving targets accessible by mouse and keyboard.
- Remove the standalone Settings button from rendering, hit testing, and focus
  traversal. Keep **Menu → Settings → Settings**, including opening and
  dismissing Settings from the keyboard, mouse, and configured shortcut.
  On dismissal, return focus to a visible opener or the editor.
- Each rule is full-width and centered within its own terminal row. The small
  gaps above and below both strokes come from the stroke within the row. At
  40×8, reserve one header row, one top rule, four document rows, one bottom
  rule, and one full-width status row. The bottom rule supersedes the
  lower-edge placement in [Document information A6](../../improvements/document-information.md#status-bar-divider).
- Share one content rectangle for renderer, caret, pointer selection and
  autoscroll, view preparation, and occlusion. Clicking a rule during ordinary
  editing leaves caret and selection intact. Floating Find and Find & Replace
  keep usable results and controls at 40×8. Dialogs may cover rule rows where
  required by their borders or controls. Recompute hit targets after resize and
  reject a click captured against obsolete geometry.

## Layout design

- In [LayoutSnapshot](../../../src/ui.rs), derive the header row, upper rule,
  content rectangle, lower rule and status row from the same terminal rect.
  With offsets relative to the terminal, they begin at `y = 0`, `1`, `2`,
  `height - 2`, and `height - 1`. Content height is `height - 4`. Render both
  rules with the centered `─` glyph and the existing white-on-black rule
  style. Use the existing
  size guard below 40×8 and ignore clicks against unsupported geometry.
- The workspace layout declares the right-hand button cluster in display
  order. Allocate its cells from the right edge using display widths and the
  existing normal button gap, then reduce the gap at compact widths. Give
  the remaining width to the tab strip. Derive keyboard focus order from the
  visible controls and restore Menu focus after dismissal when Menu was the
  opener. Render welcome controls inside the content rectangle.
- Use `content.y` for document glyphs, selection, preview, caret and screen to
  document conversions in [mouse routing](../../../src/app.rs). Use the content
  bounds for autoscroll and [resize requests](../../../src/runtime.rs). The
  [expanded search window](../../../src/ui/search.rs) ends immediately above the
  lower rule and leaves one document row above it when only four content rows
  fit. At that height, show one paged form or result row between the search
  title and bottom border. Reuse the existing form navigation and results
  toggle. At normal heights retain the two-document-row clearance. The
  minimized search bar reserves the last content row. Ensure that focus remains
  on a visible control when a resize changes the available rows.

## Acceptance and checks

- **W1.** At 80×24 and 40×8, verify both centered full-width rules, the header
  order, an active tab and close target, the editor rows, and full-width status
  text. Verify the visible spacing in macOS and Ubuntu terminals.
- **W2.** Open and dismiss Settings from Menu with mouse and keyboard. Verify
  focus restoration, outside-click behavior, and that the direct shortcut
  still works. Open Tabs and use its Switch, Details, and guarded Close.
- **W3.** Type, scroll, drag-select across viewport boundaries, and click both
  rules. Check caret and selection on the first and last visible document
  rows. Press on a control, resize, and release over a different target. The
  stale release has no side effect. Exercise Find, Find & Replace and Tab
  Details at 40×8 and enlarge and shrink while each is visible.

Run focused PTY and layout regressions for W1–W3 on normal input paths. Review
the updated Settings, status, search, and resize assertions, including the
existing status rule and tab hit tests. The completed header order including
Sessions is exercised again in [integrated acceptance S7](06_integrated_live_acceptance.md#live-scenarios).

## Validation record

The ready-for-review macOS job exposed a race in retained-stream export
feedback. The worker can deliver the export event before the next screen
update, which then replaces the outcome with stale stream status before a draw.
This ordering reproduced on the Stage 1 base.
[Failed macOS check](https://github.com/rapidclock/ede/actions/runs/48768499983/job/149926302743)

The W3 regression `export_feedback_reaches_the_first_supported_frame` delivers
the completion event before intervening stream and file-refresh updates. It
also forces a draw below 40×8 before checking the first supported status row.
It failed before the fix and passed after the UI retained the export report
until drawing. The existing export PTY test verified the destination bytes.
Formatting, Clippy, and the complete test suites passed on the macOS host and
Ubuntu guest. Independent review verified that the export guard and the
existing paste and guard status priorities were preserved.

Implementation revision `9939709b54089ac6136c12443844b2e3a3a3597f`, version
`0.2.0-stage1`. Both platforms used Rust 1.100.0.

| Check | Result |
| --- | --- |
| W1 | PTY checks passed at 80×24 and 40×8 on both platforms. They verified full-width rule glyphs and colors, header order and gaps, the clipped active heading and its close target, the four document rows, and the status row. Both native terminals showed matching centered strokes with space on either side. |
| W2 | PTY checks passed for mouse and keyboard entry through Menu, outside-click consumption, Menu focus restoration, and F5. The compact Tabs tests exercised Switch, Details, and the guarded Close path, including canceling a close with dirty text and then saving the preserved edit. F5 also opened Settings in native Ptyxis. |
| W3 | PTY checks passed for editing at the edges of the viewport, rule clicks preserving a selection, drag autoscroll beyond both rules, a stale header release after resize, and resize with Find, Find & Replace, and Tab Details open. The compact Find check also verified that the editor caret stays off the pane when covered. Native Ptyxis displayed and searched for matches at 40×8. |

- macOS 27.2.1 arm64 with Terminal, Basic profile and MesloLGS NF 14. The native
  visual check used a Stage 1 build before the search-caret fix. The final
  revision passed 438 tests with 16 ignored and passed both explicit tmux 3.8
  mouse smoke tests. Native input automation in Terminal was unavailable, so
  the interaction checks on macOS used a real PTY and the editor executable.
- Ubuntu 26.10 arm64 in local UTM with Ptyxis 50.1, VTE 0.84.1, and
  `TERM=xterm-256color`. The native check used isolated profiles with the
  default font at 80×24 and Noto Mono 24 at 40×8 to clear GTK's minimum window
  size. The final revision passed 441 tests with 17 ignored. The rerun used
  RAM-backed storage after the guest reached its `/tmp` quota.
- `cargo fmt --check`, `cargo clippy --locked --offline --all-targets -- -D warnings`,
  and `cargo test --locked --offline` passed. The independent review rechecked
  the cursor occlusion and header bounds fixes and found no remaining issues
  in the reviewed paths. Interactive mouse checks beyond visual inspection used
  the PTY suite on both platforms.
