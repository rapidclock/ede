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
  refuses more.
- A `0.3.x` binary refuses a profile in which any session has more than 64
  tabs and leaves the data in place
  ([overview decision 1](overview.md#decisions)). The README says so where it
  describes upgrading.

## Tab strip counters

- The left arrow slot and the right arrow have room for three digits (`‹149`,
  `149›`). The slot is wider only by the cells the extra digit needs.
- Layout results for sessions of up to 99 tabs are unchanged cell for cell
  except for that slot width; record the exact difference in the
  implementation notes.

## File descriptors

- A tab needs four descriptors. A full session needs 600, plus the
  descriptors for snapshots, I/O and workers that a 64-tab session already
  uses. `provide_descriptor_headroom` raises the soft limit to
  `min(hard, 2048)`, so a full session keeps at least the spare descriptors
  it has today (1024 − 256).
- When the hard limit is too low for the tabs being opened, the tab that
  cannot get its descriptors fails the way an open failure does today: an
  error on that tab or in the status row, the other tabs untouched, no data
  lost and no panic. Startup with more files than the descriptors allow
  opens what it can and reports the rest the same way.

## Memory

- Admission charges each tab 128 KiB of the buffer pool, which defaults to
  32 MiB. At 64 tabs that leaves 24 MiB for document buffers; at 150 tabs it
  would leave 12.8 MiB.
- A full 150-tab session must leave the document service at least the
  24 MiB a full 64-tab session leaves today. Measure what an admitted, parked
  tab really holds. Then either lower the per-tab charge to the measured
  bound, or grow the pool by the difference, or both, and record the
  measurement and the choice in the implementation notes.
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
| C6 | The strip shows three-digit counts without clipping at 150 tabs, at widths from the minimum strip width up. |
| C7 | With a soft descriptor limit of 256 and an ample hard limit, 150 highlighted tabs open, highlight and switch (the existing 64-tab budget test, at 150). |
| C8 | With a hard descriptor limit of 256, opening tabs until descriptors run out reports an error on the failing tab, keeps the earlier tabs working, and Quit restores the terminal. |
| C9 | The buffer pool headroom rule above holds, shown by a unit test on admission accounting. Large-file editing with 149 other tabs open works under the default limits. |
| C10 | No source or README text contains a hard-coded `64` that means the tab limit. |
| Regression | `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`, and the CI benchmarks. |

Mutation check: with the audit's limit comparison removed, C5 fails; with the
descriptor target left at 1024 and the per-tab cost unchanged, record whether
C7 fails and, if it does not, why the test still proves headroom.

Live checks pending for stage 08: 150 tabs in macOS Terminal and Ubuntu
Ptyxis, strip scrolling by wheel and arrows across three-digit counts.

## Implementation notes and amendments

None yet.

## Validation record

Pending. The stage is a design draft.
