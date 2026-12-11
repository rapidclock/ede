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
  lower-edge placement in [Document information A6](../improvements/document-information.md#status-bar-divider).
- Share one content rectangle for renderer, caret, pointer selection and
  autoscroll, view preparation, and occlusion. Clicking a rule during ordinary
  editing leaves caret and selection intact. Floating Find and Find & Replace
  keep usable results and controls at 40×8. Dialogs may cover rule rows where
  required by their borders or controls. Recompute hit targets after resize and
  reject a click captured against obsolete geometry.

## Layout design

- In [LayoutSnapshot](../../src/ui.rs), derive the header row, upper rule,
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
  document conversions in [mouse routing](../../src/app.rs). Use the content
  bounds for autoscroll and [resize requests](../../src/runtime.rs). The
  [expanded search window](../../src/ui/search.rs) ends immediately above the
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

Pending. Record W1–W3 test results, macOS and Ubuntu visual checks, exact
revision and terminal profiles, and limitations here.
