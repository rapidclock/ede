# Defect Spec: A resize during startup is lost until the next resize

Part of the 0.2.2 bug-squashing round on `bug/v0_2_2`.

## Observed behavior

`clipboard_backpressure_preserves_signal_exit_status` in `tests/terminal.rs`
failed in 1 of 20 loaded runs of the whole suite, and in 1 of 2 isolated runs
with eight CPU hogs (Linux x86_64, 4 cores, Rust 1.100.0, 0.2.1 plus this
branch). The test resizes the PTY to 40×8 right after launch. On failure, the
editor kept drawing an 80-column layout into the 40-column terminal: the status
row `Ready │ Ln 1, Col … 8.0 KiB LF │ Plain Text` wrapped one word per row, and
`expect_status("Ready")` never matched. A user who resizes the terminal while
ede starts would see the same broken layout until the next resize.

## Confirmed cause

`runtime::run` reads the terminal size for the fixed Ratatui viewport and the
initial layout. It then starts `Ingress`, whose reader thread reads the size
again as its own baseline and reports `Input::Resize` only when the size later
differs from that baseline. A resize between the two reads is already in the
reader's baseline, so no `Resize` is ever sent, and the runtime keeps the stale
size.

## Expected behavior and acceptance criteria

1. The input reader compares geometry against the size the runtime started
   with, passed into `Ingress::new`, so a resize between the runtime's read and
   the reader's start is reported as `Input::Resize` with the new size.
2. When the size has not changed since the runtime read it, no extra `Resize`
   is sent at startup.
3. Later resizes are reported as before.
4. The PTY test passes in 40 consecutive isolated runs with eight CPU hogs.

## Validation record

- Criteria 1 and 2. `ingress::tests::reader_reports_a_resize_that_happened_before_it_started`
  starts the reader on a 40×8 PTY with an 80×24 baseline and expects
  `Resize(40, 8)`, and expects nothing for an unchanged size. It failed
  (timed out with no report) with the baseline ignored, and passes with the fix.
- Criterion 3. The resize loop is unchanged after the first comparison;
  existing resize tests in `tests/terminal.rs` pass.
- Criterion 4. 40 consecutive isolated runs with eight CPU hogs: 0 failures
  (previously 1 failure in 2).
- `cargo fmt --all -- --check`, `cargo clippy --all-targets --locked -- -D warnings`
  and `cargo test` passed.
