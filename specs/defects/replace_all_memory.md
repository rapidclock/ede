# Defect Spec: Linux kills ede during a Replace All with thousands of matches

Fixed on the way to 0.5.0, in `feat/ssh-and-unlimited-tabs`. It has no version
of its own. The review of
[the same defect in the list of matches](search_results_memory.md) found it.

## Observed behavior

Where Linux limits the memory of a program (a container, a service) and the disk
is slow, a Replace All with thousands of matches can end ede, also in a small
file. It ends a moment after the change, when ede compacts the document, or at
the next change. Unsaved edits are lost.

## Confirmed cause

Linux counts what a program has written, and the disk does not have yet, as
memory of the program, and cannot free it before the disk has taken it. Several
writers never waited for the disk, or not enough:

- The tree of a document (`document::tree`) gets new pages for each replacement,
  about 32 KiB. They were written without ever waiting.
- A change in the background works on a copy of the document's files. The copy
  of the tree and of the history (`document::platform::copy_prefix`) did not wait
  either, so the next change after a large one had all of it waiting again.
- The file of staged replacements (`document::transaction`) waited after 8 MiB,
  but counted anew for each replacement and left out the 32 bytes that each
  brings. So many short ones never waited.
- Each file waited by itself at most. A Replace All in many tabs left a little in
  the text and the tree of each, and nothing added that up: 497 MB for 300
  matches in each of 100 files, and 645 MB at the next change.
- A file of a server (`document::server::fetch`), when it is opened or read again,
  did not wait at all: all of a file of 300 MB was waiting. The text of a file
  on this computer did wait.

Measured with `cachestat` for a file of `one two` lines, and `ONE` for each
`one`, then `two` for each `ONE`, on ext4:

| Matches | Waiting at the first | Waiting at the second | Size of the tree |
| --- | --- | --- | --- |
| 1,000 | 26 MB | 81 MB | 57 MB |
| 5,000 | 151 MB | 459 MB | 307 MB |
| 20,000 | 622 MB | 1,564 MB | 1,247 MB |

## Expected behavior and acceptance criteria

1. While the background changes a document (Replace All, Replace Next, a reload,
   a compaction) or reads it from a server, no more than 8 MiB of each of its
   working files, and the piece that is being written, wait in memory for the
   disk on Linux. What such work has left in the texts and trees of all documents
   is added up. The work with which that comes to 64 MiB waits for all of it.
2. The same holds for the file of staged replacements, for whichever number of
   replacements. That is so on macOS too, where one large insertion already did.
3. When the disk reports an error while ede waits for it, the change fails, says
   so, and leaves the text, its revision and Undo as they were. The kernel
   reports such an error once, for all that was written before, and what is lost
   reads as zeros without an error. So nothing of the change is used, and a
   transaction with a failed sync takes no more replacements and cannot be
   applied. An error in what another document has left does not fail the change,
   and nobody hears of it, as before: that document can be shown already.
4. Typing, also with 1,000 carets, does not wait for the tree. It waits for the
   text as before: after every 8 MiB of it, and when a compaction packs it.
5. A Replace All of 100 matches in a document with a small tree is as fast as
   before.
6. Two Replace All of 20,000 matches after each other no longer end ede on
   GitHub's machines with 256 MB and a slow disk.
7. macOS waits for nothing more than before, but for criterion 2. It has no such
   limit, and a sync is much slower there.

## Decision: only the background waits

A letter typed with 1,000 carets writes about 30 MB of the tree. With a wait
after every 8 MiB, on a disk that writes 100 MB/s, half of these letters took
more than 274 ms instead of 117 ms, and one in twenty with 100 carets took
130 ms instead of 11 ms. Someone who types looks at this. So typing does not
wait for the tree, and a document that only the background has does
(`Tree::uncached`).

Replace Next pays for this after a large change. It copies the whole tree, which
can have 64 MB before it is compacted, and now waits for that copy. With a tree of
60 MB, one Replace Next takes 70 ms instead of 28 ms on a fast disk, and about
0.6 s instead of 0.03 s on one that writes 100 MB/s. Typing goes on meanwhile.
With a small tree nothing changes. It would take a Replace Next that does not
copy the tree.

Opening a file pays too when it is the one with which all that was left comes to
64 MiB. On a disk that writes 60 MB/s a small file took 1.2 s then instead of
0.09 s. Before that, about 64 MB must have been opened or changed whose files are
still there.

What then waits while someone types stays small in all but one case, because a
tree of more than 64 MB is compacted at the next letter: 67 MB at most in 150
letters with 100 carets. With 1,000 carets, it was 94 MB in the first 50
letters, 202 MB after 100 and 412 MB after 150, because Undo needs that much of
the tree. Such typing is as before, and slow for the same reason (0.5 s for each
letter). It would take a tree that stores such a change in fewer pages.

## Validation record

Linux x86_64, 4 cores, ext4, Rust from `rust-toolchain.toml`.

- Criterion 1, in `document::prepared_edit::tests`:
  `little_of_a_background_edit_waits_for_the_disk` asks the kernel
  (`cachestat`) before each write what waits in each working file, for four
  changes of 1,000 lines after each other, and counts the syncs. Before the fix
  it failed with "125730816 bytes wait".
  `little_of_many_documents_waits_for_the_disk` asks for all files together, for
  30 documents that are opened and then changed (168 MB before the fix), and `what_a_worker_leaves_is_counted` looks at each
  kind of work. `replace_next_does_not_wait_for_what_is_gone` checks that files
  that were removed do not count.
  `document::server::tests::little_of_a_fetched_file_waits_for_the_disk` reads
  30 MB from a real server. Where the system does not say what
  waits (before Linux 6.5, and with the temporary folder on tmpfs or overlayfs)
  it only counts. `a_compaction_waits_for_the_disk_only_in_the_background` counts
  them for a compaction.
- Criterion 2: `document::transaction::tests::staged_bytes_sync_periodically`.
- Criterion 3: `a_disk_error_leaves_the_document_as_it_was`, once while pages are
  written and once while the tree is copied,
  `a_disk_error_at_the_end_leaves_the_document_as_it_was`, and
  `document::transaction::tests::a_failed_sync_ends_the_transaction`. The last one
  replaces a test in which the replacements from before a failed sync could
  still be applied. Nothing in ede did that.
- Criterion 4: `typing_does_not_wait_for_the_disk`, also with the compaction that
  typing brings, and after a change and a reload in the background.
- 43 faults planted one at a time were each noticed by one of these tests: no
  wait (in pages, in copies, in a compaction, for text, for the 32 bytes), a
  count that is not set back, that starts anew with each replacement or that
  forgets the end of a copy, an error that is ignored, not noted, or noted and
  not looked at (when staging and when applying), a wait while typing or in the
  compaction of typing, and work that does not count what it leaves, counts what
  is gone, or forgets what others left.
- The new tests pass on ext4, tmpfs, xfs and btrfs. The last two can share a text
  between files, and then less is written.
- Criterion 5. Without a memory limit, on a disk that writes 1.5 GB/s, median of
  5 runs (3 for 20,000), the first and the second change as above:

  | Matches | First, before | First, after | Second, before | Second, after |
  | --- | --- | --- | --- | --- |
  | 100 | 0.002 s | 0.002 s | 0.002 s | 0.002 s |
  | 1,000 | 0.025 s | 0.036 s | 0.044 s | 0.072 s |
  | 5,000 | 0.24 s | 0.31 s | 0.39 s | 0.56 s |
  | 20,000 | 2.16 s | 2.52 s | 4.74 s | 5.36 s |

  At most 10 MB waited in all files of the document together at the first change,
  and 15 MB at the second, looked at every 2 ms. The list of results of a search
  can have 8 MiB more.
- Many tabs, through the editor, 100 files with 300 matches each: at most 69 MB
  waited at the first change and 75 MB at the second. That such a change ended
  ede was not shown. The cause is the same.
- Criterion 6. A comparison on ten of GitHub's machines (kernel 7.0.0-1024-azure,
  256 MB, no swap): a file with 20,000 lines `one two`, Replace All of `one` by
  `ONE` and then of `ONE` by `one`, by turns with ede before (a0b83d7) and after
  the fix (cc6e642). The times are medians.

  | Disk | Out of memory, before | Out of memory, after | Both changes, before | Both changes, after |
  | --- | --- | --- | --- | --- |
  | Slowed to 60 MB/s | 15 of 15 | 0 of 15 | 12 s, then ended | 11 s and 22 s |
  | Full speed | 0 of 15 | 0 of 15 | 7 s and 16 s | 5 s and 10 s |

  ede before the fix always survived the first change, for which the kernel slowed
  it down. The kernel named `ede-search-maintain` (the compaction after it) 4
  times and `ede-search-plan` (the second change) 11 times as the thread that ran
  out. It killed the script that drove ede, which is a little larger.
- Criterion 7. These waits are compiled for Linux only.
- `cargo fmt --all -- --check`, `cargo clippy --all-targets --locked -- -D warnings`
  and `cargo test --locked` passed.
- Three separate reviews. The first found the many tabs, the files of a server, the
  cost of Replace Next, and tests that checked less than this text said. The
  second found that a large file of a server would have waited at the first letter
  typed on macOS, that an error in a document's own files was not tested at the
  end of a change, and that a text without a name was missed there. The third found
  two cases without a test. All of it is fixed or written down here. The first also named a writer that is older and not
  part of this: the copy of an unnamed tab for the next start
  (`recovery::catalog::registry::tabs`) waits only once it is complete.
