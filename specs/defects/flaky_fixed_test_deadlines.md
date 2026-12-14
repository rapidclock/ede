# Defect Spec: Fixed five-second test deadlines fail healthy code under load

Part of the 0.2.2 bug-squashing round on `bug/v0_2_2`. Test-only change.

## Observed behavior

On 0.2.1 (`c9f0662`), Linux x86_64 with 4 cores and Rust 1.100.0, 20 runs of
every test binary with `--test-threads=8` and four busy-loop CPU hogs produced
these failures beyond issue #38:

| Test | Failures / 20 | Failure |
|---|---:|---|
| `editor::tests::shared_profile_lock_covers_named_save_acknowledgement` | 9 | `editor did not reach expected state` |
| `runtime::tests::minimizing_a_busy_search_preserves_scan_and_revokes_navigation` | 5 | `missing search screen` / reveal never reached |
| `editor::search_tests::cancellation_and_close_after_commit_count_once_and_preserve_newer_input` | 4 | deadline assertion |
| `runtime::tests::newer_oversized_copy_revokes_taken_transfer` | 2 | `worker did not acknowledge command` |
| `runtime::tests::held_copy_respects_settings_and_suspension_at_delivery` | 2 | `worker did not acknowledge command` |
| `editor::tests::scratch_close_prompt_cannot_discard_a_later_peer_checkpoint` | 1 | `peer refresh did not complete` |
| `clipboard_backpressure_preserves_signal_exit_status` | 1 | raw-output deadline |

Each test passes in about 0.1 s alone. Each failure is a wait for a background
worker that ran out of its fixed budget.

## Confirmed cause

The suite had about 140 independent hard-coded wait budgets in unit and
integration tests, mostly 5 s, some 2, 3, 4 or 10 s, plus a `TIMEOUT` constant
in `tests/terminal.rs` and `tests/desktop_clipboard.rs`. With more runnable
threads than cores, a worker can be descheduled long enough to miss a 5 s
budget without any defect. Evidence: with only the
`shared_profile_lock_covers_named_save_acknowledgement` budget raised to 60 s,
four consecutive loaded runs of the library tests passed, while the unchanged
budget failed in three of four. The editor worker polls its inbox every 5 ms,
so no product-side wait explains the delay. The waits end as soon as the
expected state appears, so a larger budget costs nothing on success.

## Expected behavior and acceptance criteria

1. Every test wait that ends when an expected state appears uses one shared
   budget: `crate::test_support::{timeout, deadline}` for unit tests and
   `tests/support/mod.rs` for integration tests.
2. The budget defaults to 30 s and can be set with `EDE_TEST_TIMEOUT_SECS`
   (a positive whole number of seconds; anything else keeps the default).
3. Durations that are product behavior under test, assertions about scheduled
   times, absence windows, and sub-second or very long explicit budgets keep
   their own values.
4. Suite duration on an idle machine is unchanged.
5. No test listed above fails in 20 loaded runs (same setup as observed).

## Validation record

- Criteria 1–3. 139 waits migrated mechanically (`Instant::now() + 2–10 s`
  deadlines and `recv_timeout`/`wait_timeout*` budgets inside test code), then
  reviewed. Two assertions that compare product schedule times against now
  (`checkpoint_interval_updates_an_existing_schedule_without_interrupting_held_quit`
  and `failed_save_as_retirement_is_throttled_and_stays_nonmodal`) were
  restored to their original explicit durations. `test_support::tests::budget_parses_positive_seconds_only`
  covers the variable parsing.
- Criterion 4. Full `cargo test` took 33 s before and 36 s after on the same
  idle host (within run-to-run noise).
- Criterion 5. The 30 s budget exposed that five of the listed tests were not
  slow but blocked on a process-wide layout limit shared between concurrent
  test editors. That cause and its fix are in
  [shared_layout_slots.md](shared_layout_slots.md), which records the loaded
  stress result for both changes.
