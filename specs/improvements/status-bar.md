# Improvement Spec — Status bar and Serde publish warnings

**Branch** — `enhance/status-bar`, based on `main` at `bf5feac`.
**Release** — The user confirmed a patch increment from 0.1.5 to 0.1.6.
The user approved finalizing 0.1.6 after review of 0.1.6-dev.1.

## Current behavior and scope

The bottom row combines status feedback and cursor coordinates in one
left-aligned string. Dedicated paste, clipboard, and save-wait messages
replace that string. The follow control can occupy the rightmost 16 cells.
Tab Details has no cursor coordinates. The 0.1.5 lockfile still resolves
`serde`, `serde_core`, and `serde_derive` to 1.0.229. Cargo reported all
three versions as yanked during publication.

## Acceptance criteria

- A1. Paint the full bottom status row white on black, including empty cells
  and any follow control. Keep the control's placement, focus indication,
  and activation behavior. Theme configuration is deferred.
- A2. Left-align all existing feedback. Preserve severity prefixes,
  simultaneous notices, working and search feedback, and existing message
  updates, clearing, and takeover order. Preserve dedicated clipboard,
  paste-progress, and save-wait wording and action hints. Fit the complete
  cursor position and its thin vertical separator into remaining space
  before the follow control, or omit both if space is insufficient.
- A3. Display the one-based cursor position as `Ln 12, Col 8` in the footer
  and in Tab Details for the inspected tab, including inactive tabs. Use
  `Ln …, Col …` when the position is unavailable. Keep transient messages
  in the footer. Opening details for an inactive tab leaves the active
  document and its cursor unchanged.
- A4. At 80 and 40 columns, compare the old and new rendered rows for the
  same editor states. Preserve all previously visible feedback for a short
  status, a long warning, simultaneous notices with trailing progress,
  dedicated messages, minimized search, and the follow control. Check
  full-row colors and cursor coordinates after movement and tab changes,
  including inspection of the inactive tab.
- A5. Resolve the three affected Serde packages to compatible, non-yanked
  versions with a focused lockfile update. Preserve the declared minimum
  Rust version. Run the locked test suite and
  `cargo publish --dry-run --locked`. Record the resolved versions and
  successful packaging and verification without a yank warning for any of
  the three packages.

## Layout decisions

The footer keeps the follow control at its existing right-hand target and
starts after the startup defaults button when that button is visible.
Minimized search still adds its summary only when the complete label fits.
Its fit check uses the message space, so the cursor cannot displace it.
Columns count display cells, including tabs and wide characters, using the
same coordinates as the document viewport.

## Validation record

- A1–A4. Captured the old rows in the same editor fixtures on macOS arm64
  with Rust 1.100.0. The new footer checks failed on the base for the expected
  alignment and color differences. The checks then passed with the new
  renderer. Run `cargo test --locked --lib status_bar_preserves_visible_feedback_and_controls -- --nocapture`
  to print the rendered rows.

  | State | 80 columns | 40 columns |
  | --- | --- | --- |
  | Ready and long warning | Ready and the same clipped warning prefix remain visible. Ready has a position. | The same warning prefix remains visible and takes priority over the position. |
  | Notices and progress | Settings and syntax notices still precede the error. `working` stays visible and `Cancell` becomes `Cancelled`. | The row with simultaneous notices still ends at `Erro`. In the separate working fixture, `worki` becomes `working`. |
  | Clipboard, save wait, and paste | Clipboard feedback, `Escape cancels`, the paste signal hint and PID, and cancellation feedback remain visible in their respective states. | Clipboard and paste are still visible in full. The save-wait row still reaches `Escape c`. |
  | Minimized search and follow | `Searching…` and the focused `Pause View` control are visible in their respective states. | `Searching…` remains visible. The follow control is absent at this width as before. |

- A1–A3. The PTY check passed at 80 and 40 columns. It asserted foreground
  and background on every footer cell and checked right alignment, tab-expanded
  columns after movement, active and inactive Details, and an external refresh
  of the inspected inactive document. Focused worker checks also reproduced
  and verified the fixes for cross-tab Find, all-tabs Replace All, and
  resuming and appending to a parked stream. The narrow Unicode case verifies
  that the cursor cannot overwrite an existing warning.
- Independent review against `bf5feac` verified those cursor and layout
  fixes, reran five focused checks, and found no remaining actionable issues.
- A5. The dependency changes in `Cargo.lock` are limited to `serde`,
  `serde_core`, and `serde_derive`, each from 1.0.229 to 1.0.230. The
  packaged lockfile contains those three versions and the manifest still
  declares Rust 1.100.0. `cargo publish --dry-run --locked` packaged and
  verified 0.1.6-dev.1 successfully. Cargo emitted only the expected dry-run
  upload warning and reported no yanked versions.
- `cargo test --locked -- --test-threads=4` passed on macOS arm64 with
  Rust 1.100.0, with 424 passed and 16 ignored. Linux and the opt-in tests
  were outside local validation. `cargo fmt --check` and
  `cargo clippy --locked --all-targets -- -D warnings` passed.
- After approval, rechecked the fetched `main` at `bf5feac` and confirmed
  0.1.5 as the baseline. The manifest and lockfile now both report 0.1.6.
  On macOS arm64 with Rust 1.100.0, the locked suite again passed with
  424 passed and 16 ignored. Formatting and all-target Clippy passed.
  The locked publish dry run packaged and verified 0.1.6. Cargo reported
  no yank warnings, and the packaged lockfile retained all three Serde
  packages at 1.0.230.
