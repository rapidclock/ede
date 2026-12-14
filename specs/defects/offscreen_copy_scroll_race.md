# Defect Spec: Off-screen mouse copy tests click during an unfinished scroll

GitHub issue: [#38](https://github.com/rapidclock/ede/issues/38). Part of the
0.2.2 bug-squashing round on `bug/v0_2_2`.

## Observed behavior

`mouse_alt_click_copies_offscreen_ranges_in_both_directions` and
`mouse_shift_click_copies_offscreen_ranges_in_both_directions` in
`tests/terminal.rs` (both through `check_mouse_copy_of_offscreen_ranges`) fail
intermittently under CPU load. On 0.2.1 (`c9f0662`), Linux x86_64 with 4 cores
and Rust 1.100.0, 20 runs of the `terminal` binary with `--test-threads=8` and
four busy-loop CPU hogs failed 16 times across the two tests (Shift 12, Alt 4).
Each failure times out in `expect_raw` waiting for the OSC 52 frame, and the
status row shows `No selection` with the caret still at `Ln 4, Col 5`.

## Confirmed cause

The test sends 30 wheel-down events (3 rows each), then waits only until
`row 093` is visible and `row 003` is gone. Those conditions already hold on an
intermediate frame. Temporary logging in a failing run recorded:

```text
EDITOR hit caret 1215 extend true gesture Press(2) top 81
EDITOR ignored hit ... top 81 vs 90
```

The application had painted the frame with `top = 81` while the editor worker
had already applied the remaining wheel events and was at `top = 90`. The
extend-click was computed against the painted frame, and the editor rejected it
as stale (`Selection ignored: view changed; retry`). That rejection is the
intended safety behavior for input aimed at an outdated view
(`AppState::hit` and `Action::Hit` handling in `src/editor.rs`), so the editor
behaves correctly. The test clicked before the state it depends on had settled.

The same reasoning applies to the upward scroll later in the test: waiting
for `row 093` to disappear does not prove the 30 wheel-up events finished.

## Expected behavior and acceptance criteria

1. The test waits until the scroll has fully settled before each click: after
   scrolling down, the first document row is `row 090`; after scrolling back
   up, it is `row 000`. Waiting must observe the screen, without sleeps or
   retries.
2. The copied ranges asserted by the test are unchanged.
3. Both tests pass in 20 consecutive loaded runs of the `terminal` binary with
   `--test-threads=8` and four CPU hogs.
4. No application code changes.

## Validation record

- Reproduction before the change: 16 failures in 20 loaded runs (above).
- Criteria 1, 2 and 4. `PtyChild::expect_top_row` waits for the first
  document row to be `row 090` after scrolling down and `row 000` after
  scrolling back up. The asserted copy ranges are unchanged and only
  `tests/terminal.rs` changed.
- Criterion 3. 20 consecutive runs of the `terminal` binary with
  `--test-threads=8` and four CPU hogs on Linux x86_64 (4 cores, Rust 1.100.0):
  neither test failed. Other flaky tests seen in those runs are tracked
  separately.
- `cargo fmt --all -- --check`, `cargo clippy --all-targets --locked -- -D warnings`
  and `cargo test` passed.
