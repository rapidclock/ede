# Defect Spec: Parallel tests starve on a process-wide two-layout limit

Part of the 0.2.2 bug-squashing round on `bug/v0_2_2`.

## Observed behavior

After the shared test wait budget was raised to 30 s
([flaky_fixed_test_deadlines.md](flaky_fixed_test_deadlines.md)), these unit
tests still failed under load (Linux x86_64, 4 cores, `--test-threads=8`, four
CPU hogs), now after waiting the full 30 s:

- `runtime::tests::minimizing_a_busy_search_preserves_scan_and_revokes_navigation`:
  `search never reached its reveal read; screen None` (no first frame at all).
- `runtime::tests::newer_oversized_copy_revokes_taken_transfer` and
  `runtime::tests::held_copy_respects_settings_and_suspension_at_delivery`:
  `worker did not acknowledge command`.
- `editor::tests::shared_profile_lock_covers_named_save_acknowledgement`:
  `editor did not reach expected state`.
- `editor::search_tests::cancellation_and_close_after_commit_count_once_and_preserve_newer_input`.

Each passes in well under a second alone. Waits of 30 s mean the workers were
blocked, not slow.

## Confirmed cause

`text.rs` admitted at most two live layout allocations (3 MiB each) through a
process-wide counter (`LIVE_LAYOUTS`). A `View` holds its slot until the last
reference drops, and an editor keeps its latest view on its screen. The
production binary runs one editor per process, so the limit meant "two per
window". The unit-test process runs many editors at once. Their retained views
used up both slots, so other tests' workers spun in `LayoutLease::acquire`
before they could publish a frame or acknowledge a command. When the slot
holders were themselves waiting on a blocked worker, the waits formed a cycle
that ended only when some test timed out and dropped its editor. The
`editor::tests::windows()` mutex already documented this hazard for tests with
two windows, but other tests did not take it.

Evidence: with the limit raised to 64 as an experiment, 6 of 6 loaded runs of
the library tests passed, and each run took about 8.7 s instead of 12–30 s.

## Expected behavior and acceptance criteria

1. Each editor worker owns its own layout budget (`text::LayoutBudget`) of two
   live layouts, passed explicitly to `Text::view` and
   `Text::view_revealing_match`. A third layout for the same window waits until
   one is dropped. Another window's budget is independent.
2. Byte accounting and the high-water mark used by resource tests are kept per
   budget, so the 6 MiB layout ceiling is still asserted per window.
3. Production behavior is unchanged: one editor per process still has two
   slots.
4. The `windows()` serialization guard is removed because it is no longer
   needed.
5. None of the tests above fails in 20 loaded runs.

## Validation record

- Criteria 1 and 3. `text::tests::layout_budget_admits_two_live_views_per_window`
  shows two views admitted, a third blocked until one drops, and a second
  window unaffected. A mutation allowing three slots failed it with
  `a third live layout was admitted`.
- Criterion 2. `text::tests` ligature test and the managed-corpus editor test
  assert `LayoutBudget::high_water() <= 6 MiB` for their own window.
- Criterion 4. All 25 `windows()` uses and the guard were removed. Library
  tests went from about 9.7 s to 7.1 s on an idle host.
- Criterion 5. 20 runs of every test binary with `--test-threads=8` and four
  CPU hogs (Linux x86_64, 4 cores): none of the tests above failed. The only
  failure in those runs was `mouse_tabs_overflow_and_stale_release` (1 of 20),
  timing out on `body-1` after pressing the next tab and F8. Probable cause:
  the test sent both as soon as the first tab was ready, while the other six
  tabs were still opening in the background, so neither had a target. It did
  not reproduce in 60 isolated loaded runs. The test now waits until `tab-1`
  is in the strip first.
- `cargo fmt --all -- --check`, `cargo clippy --all-targets --locked -- -D warnings`
  and `cargo test` passed.
