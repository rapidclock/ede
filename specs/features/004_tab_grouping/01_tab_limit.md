# 01 — Tab limit

Stage version `0.4.0-dev.1`. Base `feat/tab-grouping`. Implementation branch
`stage/tab_limit` when authorized.

## Outcome

A session holds up to 150 tabs. Everything sized for 64 tabs (startup
arguments, messages, the strip's arrow counts, file descriptors, the buffer
pool and the catalog audit) is sized for 150. Nothing else changes for the
user.

## The limit

- `TAB_LIMIT` in [`src/lib.rs`](../../../src/lib.rs) becomes 150. It keeps
  its meaning: the most ordinary tabs in one session, and the most startup
  file arguments. Scratches retained in Recovery still count where they
  count today.
- No message spells the number out. Every text that says `64` today takes it
  from `TAB_LIMIT`: `150 open tabs` on admission and in the registry,
  `Destination exceeds 150 open tabs`, `Maximum 150 startup tabs, including
  Stdin`, `Expected at most 150 startup paths`, the session search's free-tab
  count and the Replace All refusal.
- The catalog audit accepts up to 150 ordinary tabs per session and still
  refuses more. The legacy migration's overflow threshold follows the
  constant too.
- A `0.3.x` binary refuses a profile in which any session has more than 64
  tabs and leaves the data in place
  ([overview decision 21](overview.md#decisions)). That includes a `0.3.x`
  window still running when a 65th tab is added from a `0.4.0` window: its
  session changes stop being saved until it is restarted with the new
  version. The README says both where it describes upgrading, and tells the
  user to quit windows of older versions first.

## Tab strip counters

- The left arrow slot and the right arrow have room for three digits (`‹149`,
  `149›`). The slot is wider only by the cells the extra digit needs.
- Layout results for sessions of up to 99 tabs are unchanged cell for cell
  except for that slot width; record the exact difference in the
  implementation notes.

## File descriptors

- A tab needs four descriptors, and a window keeps the tabs of every
  session it has visited. Three full sessions are 768 descriptors today,
  leaving 256 of 1024 spare; at 150 tabs they are 1,800.
  `provide_descriptor_headroom` raises the soft limit to `min(hard, 4096)`.
  Verify by measurement that a window holding three full 150-tab sessions
  keeps at least the spare descriptors that three full 64-tab sessions leave
  today, and record the numbers.
- When the hard limit is too low for the tabs being opened, the tab that
  cannot get its descriptors fails the way an open failure does today: an
  error on that tab or in the status row, the other tabs untouched, no data
  lost and no panic. Startup with more files than the descriptors allow
  opens what it can and reports the rest the same way.

## Memory

- Admission charges each tab 128 KiB of the buffer pool, which defaults to
  32 MiB. At 64 tabs that leaves 24 MiB for document buffers; at 150 tabs it
  would leave 13.25 MiB.
- A full 150-tab session must leave the document service at least the
  24 MiB a full 64-tab session leaves today. A window that has visited three
  full sessions (450 tabs) must keep at least the 8 MiB that three full
  64-tab sessions leave today. Measure what an admitted, parked tab really
  holds. Then either lower the per-tab charge to the measured bound, or grow
  the pool by the difference, or both, and record the measurement and the
  choice in the implementation notes.
- When a further session cannot be admitted, the attach is refused as today
  and the current session is untouched.
- The memory-capped benchmarks in CI (256 MiB) keep passing with their caps
  unchanged.
- Parking a highlighted tab still releases its projection charges: with 150
  highlighted tabs open, the active tab highlights and edits normally.

## Responsiveness

With 150 tabs open in one session:

- Switching tabs, opening the Tabs pane, scrolling the strip and typing in
  the active tab stay within the interaction budgets the existing terminal
  tests enforce for 64 tabs.
- Attaching a second window to the session, and a window's reconcile after
  another window changes the session, complete without a visible stall.
  Replace any step that is quadratic in the number of tabs if it shows up in
  measurement; record the numbers.

## Acceptance and checks

| Check | Criterion |
| --- | --- |
| C1 | 150 named files given on the command line open as 150 tabs; the 151st argument is a usage error naming 150. With piped stdin the limit is 149 files plus Stdin. |
| C2 | Opening a 151st tab in a full session is refused with `150 open tabs`; nothing else changes. |
| C3 | Moving tabs into a session that would exceed 150 is refused whole with `Destination exceeds 150 open tabs`. Close Session's Move All reports the free room against 150. |
| C4 | Session search reports free tabs against 150, and Replace All across unopened files is refused when the affected files would not fit in 150 tabs. |
| C5 | The catalog audit accepts a session with 150 ordinary tabs and rejects 151. A profile with 150 tabs survives Quit and relaunch with order, carets and scratches intact. |
| C6 | Where the strip draws arrows, three-digit counts are never clipped at 150 tabs. Record the narrowest strip that still draws arrows (11 cells today); narrower strips draw none, as today. |
| C7 | With a soft descriptor limit of 256 and an ample hard limit, 150 highlighted tabs open, highlight and switch (the existing 64-tab budget test, at 150). |
| C8 | With a hard descriptor limit of 256, opening tabs until descriptors run out reports an error on the failing tab, keeps the earlier tabs working, and Quit restores the terminal. |
| C9 | The buffer pool headroom rules above hold for one full session and for three, shown by a unit test on admission accounting. Large-file editing with 149 other tabs open works under the default limits. |
| C10 | No source or README text contains a hard-coded `64` that means the tab limit. |
| C11 | One window attaches a second and a third full 150-tab session in turn and returns to the first: every attach succeeds under a soft descriptor limit of 256 with an ample hard limit, tabs in each session open and edit, and the spare-descriptor rule holds. An attach that cannot be admitted is refused with the current session intact. |
| C12 | The legacy migration's overflow threshold is 150. |
| Regression | `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`, and the CI benchmarks. |

Mutation check: with the audit's limit comparison removed, C5 fails; with the
descriptor target left at 1024 and the per-tab cost unchanged, record whether
C7 fails and, if it does not, why the test still proves headroom.

Live checks pending for stage 08: 150 tabs in macOS Terminal and Ubuntu
Ptyxis, strip scrolling by wheel and arrows across three-digit counts.

## Implementation notes and amendments

No requirement changed. Measurements are from a release build on Linux
(4 cores) unless they say otherwise.

### Memory: a separate allowance for tabs

- **What a tab holds.** Beyond its shared document, a parked tab holds its
  view state and the caret positions of up to 1,024 undo steps. The undo and
  redo positions now live in one bounded queue (`UndoViews`) instead of two
  stacks that could each grow to the full depth, so the bound is 80 KiB. With
  16 KiB for the rest, a tab is charged 96 KiB (`TAB_CHARGE`) instead of
  128 KiB; `tab_charge_covers_a_full_undo_history` checks the bound.
- **Where it is charged.** Tabs no longer draw on the 32 MiB buffer pool.
  They have their own 48 MiB allowance (`StorageLimits::tab_bytes`), enough
  for 512 tabs. This is "lower the charge and grow the pool", with the growth
  reserved so that tabs and document buffers cannot starve each other. Each
  open document still keeps 32 KiB of the buffer pool.
- **Free buffer pool with every file loaded** (default limits): 24.8 MiB
  after one full session, 18.9 MiB after two, 13.0 MiB after three. The
  requirement is 24 MiB and 8 MiB. 0.3.2 did not in practice reach its own
  figure for three: with three full 64-tab sessions of small `.rs` files it
  refuses files of the third with `aggregate buffer budget`.
- After three full sessions the allowance admits 62 more tabs. A fourth
  session with more is refused with `Storage resource limit: memory for open
  tabs`, and the current one stays.
- Existing gap, unchanged here: the extra selections of a multi-caret undo
  step are not charged to any budget.

### Descriptors

| Full sessions in one window | 0.3.2, 64 tabs | This stage, 150 tabs |
| --- | --- | --- |
| 1 | 266 open | 610 open |
| 2 | 522 open | 1,210 open |
| 3 | 778 open (from four a tab), 246 of 1,024 spare | 1,810 open, 2,286 of 4,096 spare |

- With a hard limit of 256, tabs used every descriptor, and Save in the tabs
  that did open then failed with the same error. Opening a tab is now refused
  with `Too many open files` when fewer than 32 descriptors would stay free
  (`platform::check_descriptors`), so saving, recovery and the clipboard keep
  working.

### Strip counters

- The left slot is five cells: `‹`, up to three digits and a left divider.
  For up to 100 tabs, a strip of 11 cells, which has no room for the wider
  slot, keeps today's four, so the narrowest strip with arrows is still
  11 cells. With more than 100 tabs it is 13 cells.
- For sessions of up to 99 tabs the only difference is that extra cell, from
  12 cells of strip up. On an 80-column window with seven tabs, `‹1 │`
  becomes `‹1  │` and the headings after it start one cell later.
- Whether arrows fit is decided once from the widest count the open tabs can
  reach, not from the counts shown, so scrolling never adds or removes them.

### Speed

| Release build, `.rs` files | 0.3.2, 64 tabs | This stage, 150 tabs |
| --- | --- | --- |
| First text after launch | 0.12 s | 0.30 s |
| Last tab loaded after launch | 1.99 s | 3.29 s |
| Switch tab, first output, median / max | 0.8 / 1.7 ms | 0.9 / 1.9 ms |
| Type a character, first output | 0.7 / 2.6 ms | 0.8 / 3.2 ms |
| Scroll the strip | 0.7 / 2.6 ms | 1.0 / 2.1 ms |
| Open the Tabs pane | 21 to 24 ms | 21 to 24 ms |
| Attach a session, first text | 0.02 s | 0.02 to 0.04 s |
| Return to a visited session | 0.02 s | 0.02 to 0.04 s |
| Peer window shows a new tab | 0.11 s | 0.13 s |
| Idle CPU, one / two / three sessions | 3% / 4% / does not open | 5% / 8% / 13% |

- Loading and idle work grow in proportion to the tabs. Four steps that did
  not were replaced:
  - Leaving a session published the catalog once per tab whose view had
    moved: 3.4 to 3.8 s for 150 tabs in a debug build. `Change::Views`
    publishes them together, and leaving takes about 50 ms.
  - The registry's search for scratch objects no longer in use read the
    catalog once per object; it is one pass now.
  - The strip searched for its last visible heading by laying the strip out
    again for every candidate; it is one forward pass now.
  - Polling for tabs still to load looked every tab up by its ID; it uses the
    tab it already has.
- A 200 MiB file with 149 other tabs open is ready in 0.02 s after switching
  to it, shows an edit in 64 ms and saves in 0.8 s.

### For later stages

- Stage 04 describes the same five-cell slot. The four-cell fallback on an
  11-cell strip and the 13-cell minimum above 100 tabs are what this stage
  leaves in `add_tab_strip`.
- Per-tab catalog changes that apply to many tabs at once should be one
  `Change`, as `Views` is: each publication syncs the whole catalog.
- A terminal test must wait for `Ready` before typing into a tab that has
  just been shown. Its text can be a read-only preview, and input is ignored
  until the file is validated.

## Validation record

Status: implemented on `stage/tab_limit` at `0.4.0-dev.1` (`ede --version`
reports `ede 0.4.0-dev.1`). The live checks are in
[stage 08](08_integrated_live_acceptance.md#validation-record).

| Check | Evidence |
| --- | --- |
| C1 | `tests/cli.rs`: the parser's limit tests at 149, 150 and 151, and `too_many_file_arguments_name_the_limit`. `tests/terminal.rs`: `a_full_session_of_highlighted_tabs_keeps_foreground_budget` starts with 150 files. |
| C2 | `a_full_session_survives_quit_and_relaunch` (Ctrl+N in a full session) and `shared_session_capacity_is_reused_after_a_peer_closes_a_tab`. |
| C3 | `move_tabs_rechecks_capacity_and_reconciles_parked_destination`; `move_all_is_atomic_and_preserves_order_and_recovery` (`room for 2` with 148 tabs). |
| C4 | `replace_all_refuses_past_the_tab_limit` (one free tab with 149 open) and `replace_all_fits_exactly_the_free_tabs`. |
| C5 | `audit_accepts_a_full_session_and_rejects_one_tab_more`; `a_full_session_survives_quit_and_relaunch` (148 files, two scratches, order, a moved caret). |
| C6 | `tab_strip_shows_three_digit_counts_at_the_tab_limit`; narrowest strips above. |
| C7 | `a_full_session_of_highlighted_tabs_keeps_foreground_budget`. |
| C8 | `running_out_of_descriptors_fails_only_the_tab_being_opened` (100 files; also saves and quits). |
| C9 | `a_window_visits_three_full_sessions_and_refuses_a_fourth` (headroom after one and three sessions); `a_large_file_edits_beside_a_full_session` (32 MiB). |
| C10 | `git grep` for 59 to 66 over `src`, `tests` and `README.md`: none left means the tab limit, except README's note on what 0.3.x accepts. |
| C11 | `a_window_visits_three_full_sessions` (PTY, soft limit 256; the spare descriptors are counted on Linux only) and the C9 unit test (refused attach). |
| C12 | `migration_keeps_overflow_and_missing_objects_in_the_owning_session`, driven by `TAB_LIMIT + 5`. |

Leaving a session is covered by
`leaving_saves_views_only_on_unchanged_rows`: rows that moved, closed or
changed content keep the catalog's view.

Mutation checks:

- With the audit's limit comparison disabled,
  `audit_accepts_a_full_session_and_rejects_one_tab_more` fails.
- With the descriptor target back at 1024, C7 still passes: one full session
  needs about 610 descriptors, and the test starts from a soft limit of 256,
  so it proves that the limit is raised but not how far. C11's terminal test
  proves how far: it fails in the second session with `Too many open files`.
- With `check_descriptors` disabled, C8 fails: Save has no descriptor left.
- With the two unchanged-row conditions in `prepare_views` joined by "or", the
  test above fails.

Linux container (Rust 1.100.0): `cargo fmt --check`, `cargo clippy
--workspace --all-targets --locked -- -D warnings` and `cargo test --workspace
--locked` with `ulimit -Sn 256` pass. In CI on
[PR 60](https://github.com/rapidclock/ede/pull/60) the memory-capped
benchmarks pass with their caps unchanged, and every new test passes on macOS.

The first macOS run failed two older terminal tests, both timing races that a
busier machine exposes. Each was reproduced with a forced delay and fixed in
the test:

- `escape_cancels_a_running_folder_search`: with many files found before
  Escape, the notice it looks for is below the visible rows of Search Details.
  The test now scrolls to the end.
- `tab_at_a_tiny_size_keeps_the_quit_confirmation_on_cancel`: a late frame
  could be taken for the next one, so the size was changed back before the
  editor saw it. The test now waits for that frame.

Tests that open about a hundred tabs or more now run one at a time.

### Review

One independent review pass per `REVIEW.md` found no blocking defect. This
stage added the missing test for stale rows when leaving a session, gave the
tab allowance its own error text instead of the buffer pool's, and corrected
the evidence for C4. It noted that path copies draw on the buffer pool, so
the 24 MiB after one full session holds for paths of up to about 670 bytes
on average.

Pending for stage 08: 150 tabs in macOS Terminal and Ubuntu Ptyxis, and strip
scrolling by wheel and arrows across three-digit counts.
