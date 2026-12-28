# Defect Spec: Linux kills ede while it lists very many matches

Fixed on the way to 0.5.0, in `feat/ssh-and-unlimited-tabs`. It has no version
of its own.

## Observed behavior

A search that finds a huge number of matches in a huge file can end ede: where
Linux limits the memory of a program (a container, a service) and the disk is
slow, the kernel kills it. Unsaved edits are lost.

It was seen in GitHub's check "Search and replacement with constrained memory,
dense corpus", which gives ede 256 MB: a file of 1 GiB with half a billion
lines `x`, and a search for `x`. The check failed now and then with
`oom-kill`, for example at 79a5220, 5abac1b and 06d0bc7. It also failed with
the code of stage 6 (9ec6e2c), so it is older than the stages in which it was
noticed. The writing code is the same in 0.4.0.

## Confirmed cause

The matches of a search go to a working file, 16 bytes for each
(`src/editor/search/results.rs`). ede wrote them without ever waiting for the
disk. Linux counts what is written but not yet on the disk as memory of the
program, and cannot free it before the disk has taken it.

The kernel's report of one kill (run 51927532879, job "Dense stage6 3", kernel
7.0.0-1024-azure) shows this directly:

- The thread `ede-search-scan` was in `pwrite64`, with 64 KiB for the offset
  `0xed30000`, which is 248.7 MB (decimal) into the file.
- 240.7 MB waited for the disk and 8.4 MB were on their way, together 249.1 MB.
  So all results that had been written were still in memory.
- ede's own memory was 2.4 MB.

The text of a document waits for the disk after every 8 MiB when it is opened
(`document::source`). The list of matches did not.

Replace All has the same weakness in two other files: the tree of a document
(`document::tree`) never waits, and the file of staged replacements
(`document::transaction`) only within one replacement. The review measured
645 MB waiting after 20,000 replacements. That is
[a defect of its own](replace_all_memory.md) and not part of this one.

## Expected behavior and acceptance criteria

1. While a search lists its matches, no more than 8 MiB of them, and the 64 KiB
   that are being written, wait in memory for the disk on Linux. That holds for
   all tabs of a search together, because they share the file, and also after a
   tab that was not finished.
2. When the disk reports an error while ede waits for it, the search and its
   count go on, and the list says that it is incomplete. The kernel reports such
   an error once, for all that was written before, and what is lost reads as
   zeros without an error. So the results of all tabs in the file go, not only
   those of the tab that was being searched. The list also says so when the
   search is cancelled or stops before that tab is finished. An error in what is
   written after the last wait of a search (less than 8 MiB) is not noticed, as
   before.
3. A search with fewer than about half a million matches (8 MiB) is as fast as
   before. `full_scan_ms` of the benchmark does not change.
4. The benchmark is no longer killed on GitHub's machines.
5. macOS is unchanged. It has no such limit, and a sync is much slower there.

## Decision: `sync_data` and not `sync_file_range`

`sync_file_range` lets the search go on while the disk works, and costs less
(32 MiB of `x`, 16.8 million matches: 0.45 s against 0.57 s, and 0.41 s without
either). But it does nothing for a file in overlayfs, which is what a container
has: of 32 MB written there, 32 MB were still waiting after it, and none after
`fdatasync`. Containers are where the limit is most common, so ede uses
`sync_data`, as for the text of a document.

## Validation record

Linux x86_64, 4 cores, ext4, Rust from `rust-toolchain.toml`.

- Criterion 1. `editor::search::results::tests::few_results_wait_for_the_disk`
  asks the kernel (`cachestat`) after each write what waits, for one match, a
  part that is cut off, one tab with 24 MiB of results and 64 tabs with 24 MiB
  between them. It failed before the fix ("8454144 bytes wait"). It tests nothing
  where the system does not say what waits: before Linux 6.5, and with the
  temporary folder on tmpfs or overlayfs.
- Criterion 2, with injected errors:
  `editor::search::results::tests::a_failed_sync_loses_the_results_of_all_tabs`,
  and in `editor::search::tests` `a_disk_error_empties_the_list_and_not_the_count`
  and `a_cancelled_search_says_what_a_disk_error_took`.
- Ten faults planted one at a time were each noticed by one of these tests: no
  sync, the count of what waits not set back, a sync by position in the file and
  not by count, the error of the sync ignored, the loss not noted, a lost file
  still read, a later tab still written to it, its parts still listed, and the
  loss of matches or of changes not said.
- Criterion 3. Without a memory limit, on a disk that writes 1.5 GB/s, from
  Enter until the count shows, median of 5:

  | Matches | Before | After |
  | --- | --- | --- |
  | 0.5 million | 0.04 s | 0.04 s |
  | 2 million | 0.06 s | 0.10 s |
  | 17 million | 0.41 s | 0.59 s |
  | 67 million | 1.61 s | 2.41 s |

  On a disk limited to 100 MB/s, 4 million matches took 0.15 s before and
  0.71 s after, which is the time the disk needs for them.

  `large_search_and_replace_benchmark` (dense, 1 GiB), two runs each:
  `full_scan_ms` 402 and 360 before, 341 and 397 after. It searches for a word
  with 1,024 matches. The search for `x`, which writes the many results, is
  cancelled in it after a moment.
- Criterion 4. A comparison on ten of GitHub's machines (kernel 7.0.0-1024-azure,
  256 MB, no swap): a search for `x` in 256 MiB of `x` lines, for 12 seconds, by
  turns with ede before (49c290b) and after the fix (72a52db).

  | Disk | Before: out of memory | After: out of memory |
  | --- | --- | --- |
  | Slowed to 60 MB/s | 20 of 20 | 0 of 20 |
  | Full speed | 2 of 20 | 0 of 20 |

  Each time the kernel named `ede-search-scan` as the thread that ran out. It
  killed the script that drove ede, which is a little larger; in the benchmark it
  kills ede. A first comparison with 40 runs of each kind, before the changes
  for a disk error (754a2b6), had 40 and 2 before the fix and none after it. The
  benchmark itself passed with the fix.
- Criterion 5. The sync is compiled for Linux only.
- `cargo fmt --all -- --check`, `cargo clippy --all-targets --locked -- -D warnings`
  and `cargo test --locked` passed.
- Two separate reviews. The first found criterion 2 only met for the last tab,
  weak tests, and the defect of Replace All named above. The second found that a
  cancelled search did not say what was lost. All of it but Replace All is fixed
  here.
