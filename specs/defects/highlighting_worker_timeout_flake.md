# Defect Spec: Highlighting tests fail when the syntax worker times out under load

Branch `bug/highlighting_worker_timeout_flake`, merged into `feat/folders`
(PR #54, retargeted from `main` at the human's request on 2026-12-18).
Test-only change; it ships with the feature's version (`0.3.0-stage7` at
the time) and has no version bump of its own.

## Observed behavior

On macOS CI (GitHub Actions `macos-latest`, run 50262970885, first attempt,
for PR #53 at `9ca0487`), `tests/highlighting.rs` failed:

```text
---- markdown_resolves_adjacent_references_left_to_right stdout ----
thread 'markdown_resolves_adjacent_references_left_to_right' panicked at tests/highlighting.rs:114:9:
unexpected response [82, 82, 84]:
```

`[82, 82, 84]` is `RRT`: READY (open), READY, then TIMEOUT for the
projection. A re-run of the same job passed with no change. The test passes
locally in well under a second.

## Confirmed cause

Each `tests/highlighting.rs` request runs the shipped `ede
--ede-syntax-worker` and asks for a projection with a 250 ms budget, the
production maximum (`src/syntax/wire.rs`, `ANALYSIS`). On a loaded runner a
correct worker can exceed that budget, answer TIMEOUT, and exit cleanly, which
is the intended production fallback (the document is shown uncolored).
`Reply::parse` accepts only a `RRD…` reply, so a timeout fails the test
although the worker behaved correctly.

Reproduction: the same request with its projection budget lowered from 250 ms
to 1 ms (a scratch-only test over a 2,000-copy reference-link document)
fails every run with the identical `unexpected response [82, 82, 84]` panic.

## Expected behavior and acceptance criteria

1. A highlighting test that receives exactly `RRT` from a worker that exited
   successfully repeats the same request in a fresh worker, up to a fixed
   number of attempts, before judging the reply.
2. Any other reply (a range reply, INVALID, BUDGET, a crash, a timeout on
   every attempt) is judged as before, so a real regression still fails.
3. Production code, the worker protocol and the 250 ms budget are unchanged.
4. Tests that deliberately check failure replies (the heap-limit test) are
   unchanged.

## Validation record

macOS 27.2 (Apple silicon), Rust stable, on `main` at `e095149` plus this
change. After the retarget, `feat/folders` (`fe61f20`) was merged into the
branch, keeping its `Cargo.toml` and `Cargo.lock`; the checks below were
rerun on the merge.

- Reproduction before the fix: a scratch test sending the
  `markdown_resolves_adjacent_references_left_to_right` request shape over a
  2,000-copy document with a 1 ms projection budget failed with
  `unexpected response [82, 82, 84]`, the CI failure. Not committed.
- Criteria 1–2: `timed_out_requests_are_retried_a_bounded_number_of_times`
  drives `retry_timeouts` with scripted replies: two timeouts then a range
  reply take three runs and return the range reply; an INVALID reply is not
  retried; constant timeouts stop after `TIMEOUT_ATTEMPTS` (5) and return the
  timeout. It failed before the retry existed (`left: (1, [82, 82, 84])`).
  Deliberate breaks: retrying every successful reply fails it with
  `left: (5, …)`; capping at two attempts fails it with `left: (2, …)`.
- Criterion 2, end to end: the 1 ms scratch request retried four times, then
  failed with the same `unexpected response [82, 82, 84]`.
- Criteria 3–4: the diff touches only `tests/highlighting.rs` and this spec.
  The heap-limit test still calls `run_command` directly.
- `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`:
  clean. `cargo test --locked`: 679 passed, 0 failed.
- Review: self-review against `REVIEW.md` (test-only change of one helper).
- Limitation: the CI flake itself is load-dependent and was not reproduced
  on a runner; the fix is judged by the deterministic reproduction above.
- CI against `main` (`59c0cd8`): green on Ubuntu and macOS after re-runs
  (a runner that never started; an unrelated
  `clipboard_backpressure_preserves_signal_exit_status` flake). CI on the
  merge with `feat/folders` (`94330a0`, run 50291258570, macOS): green.
