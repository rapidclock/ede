# 02 — Saved Tab list

Stage version `0.5.0-dev.2`. Base `feat/ssh-and-unlimited-tabs` with stage 01
merged. Implementation branch `stage/saved_tab_list`.

## Outcome

Nothing changes on screen. The profile's `catalog` file, which holds every
Session with its Tabs, pins and groups, is no longer rewritten in full for
each change. While ede 0.5.0 runs, a change appends one small checked block.
The cost of a change no longer grows with the number of Tabs.

Measured on 0.4.0 (release build, Linux, 4 cores): adding one Tab takes
1.6 ms with 150 Tabs in the profile, 28 ms with 2,000 and 570 ms with five
Sessions of 2,000. The rewrite and its audit, which rereads the file once
per 128 records, are the cause.

Two rules that the user approved depend on this stage:

- ede 0.5.0 does not start while an older ede has the same profile open, and
  says to quit that one first.
- ede 0.4.x refuses a profile that has a Session with more than 150 Tabs or
  a Session on a server, and leaves the data in place. A profile that has
  neither still opens in 0.4.x once every 0.5.0 Instance has quit.

## Terms

- **Image.** An Instance's in-memory copy of all catalog records, with its
  generation, and the identity (device and inode) and valid length of the
  file it was read from.
- **Base.** The complete set of records at the start of a catalog file.
- **Block.** One change, appended after the base.
- **Journal mode.** The catalog has the magic `EDECAT03` and may have blocks.
- **At rest.** The catalog has the magic `EDECAT02`, which is the format of
  0.2.x to 0.4.x, and no blocks.

## File format

All integers are little-endian. Record payloads are encoded exactly as in
`EDECAT02` ([`codec.rs`](../../../src/recovery/catalog/codec.rs)); this stage
adds no record kind and changes no record layout.

At rest, unchanged:

```text
 0  8  "EDECAT02"
 8  8  generation
16  8  record count
24  …  records: u32 length, payload
```

Journal mode:

```text
 0  8  "EDECAT03"
 8  8  base generation
16  8  base record count N
24  8  base bytes B: the length of the N records that follow
32  4  CRC-32 of bytes 0 to 31
36  4  zero
40  B  N records: u32 length, payload
40+B   zero or more blocks
```

A block:

```text
 0  4  "EDEB"
 4  4  length L of everything after byte 11, including the last CRC
 8  4  CRC-32 of bytes 0 to 7: the header's own check
12  8  generation: the previous generation plus one
20  4  operation count K, at least 1
24  …  K operations
 …  4  CRC-32 of the block from its first byte to its last operation
```

The header has a check of its own so that a damaged length can not send
the reader to a wrong place, and the four letters let the reader look for
blocks behind bytes it can not read (Reading, step 3).

An operation:

| Code | Meaning | Bytes after the code |
| --- | --- | --- |
| 1 | Put a record | u32 length and the record payload |
| 2 | Remove a record | one byte for what (1 Session, 2 Tab, 3 group, 4 receipt) and its 16-byte ID; for a receipt the ID is the Instance's |

- CRC-32 is the IEEE polynomial used by zlib and PNG (reflected,
  `0xEDB88320`, initial value and final XOR `0xFFFFFFFF`). It is implemented
  in the crate; no dependency is added.
- **Put** replaces the record with the same identity (a Session, Tab or
  group by its ID, a receipt by its Instance) or adds it. A replaced Session
  keeps its position among the records. A replaced Tab or group moves to the
  end, and so does every added record. This is the order today's rewrite
  produces, which keeps a Session's record ahead of its Tabs and the
  `default` Session first.
- A block is at most 4 MiB. A change that needs more is published as a
  compaction (below).
- Limits of `EDECAT02` stay: a record is at most 64 KiB.

## Reading

Every read and write of the catalog happens under the registry lock
(`registry.lock`), including the 250 ms observation of each Instance. One
reader does not take it today, `Registry::unconfirmed` (used by
`transact_made`); from this stage it does. The rules below rely on the
lock.

The Image sits behind a mutex inside `Registry`, because many readers take
`&self` (`snapshot`, `page`, `dead_stream`, `created_at`, `close_survey`,
`unconfirmed` and others) and each must be able to refresh it.

**Loading** (a full read), under the lock:

1. Read the magic. `EDECAT02`: read and audit as today; this is the base and
   there are no blocks. `EDECAT03`: check the header's CRC, that `40 + B` is
   within the file, and that exactly N records fill B bytes; audit the base
   as a whole. Any other magic is refused as today (`Unsupported recovery
   catalog; existing data retained`).
2. Read blocks in order from the end of the base. At a place that is not
   the end of the file, a block is **complete** when its header is intact
   (the four letters, a length between 21 and 4 MiB, the header's check),
   it lies wholly inside the file, and its last CRC matches. A complete
   block must also have a generation one more than the previous and
   operations that decode and apply (next section); one that does not is
   damage (step 4).
3. When what starts at such a place P is **not** a complete block, ede
   looks at everything from P to the end of the file:
   - **A complete block starts somewhere after P.** ede searches for the
     four letters and tests each place. Then changes that were made lie
     behind bytes that can not be read. This is damage (step 4).
   - **The rest is longer than one block can be** (4 MiB plus 12 bytes).
     Damage.
   - **Otherwise the rest is an unfinished append.** The holder of the
     lock cuts the file at P and syncs it. No error is reported, because a
     change whose block did not reach the disk whole was never
     acknowledged.
4. **Damage** is refused with the file left as it is: a base that fails
   its checks; a complete block whose generation does not follow, or whose
   operations do not decode (for example a record kind this ede does not
   know) or do not apply; and the two cases of step 3. Startup, or the
   operation, stops with the existing texts (`Recovery catalog is damaged
   or truncated; existing data retained`, `Invalid session catalog
   record`, `Unknown session record kind`, and the others).

Why this is the right line:

- An append is one write of a whole block, made under the lock, and the
  next append starts only after the tail has been checked. So a crash
  leaves at most one unfinished block at the end: a first part of it,
  zeros, or, where the block crosses a page of the file system, zeros
  followed by its later part. None of these holds a complete block, and
  none is longer than a block.
- A complete block is never cut, whatever lies before it: its change may
  have been acknowledged, and objects of the recovery store that it
  replaced may already be gone (`registry.rs` reclaims them after the
  commit). A damaged length in an earlier block can not hide it, because
  the search does not depend on lengths.
- What can not be told apart is damage to the last block or blocks with
  nothing complete behind them. Those bytes can not be read either way;
  they are treated as an unfinished append.

**Refreshing** the Image, under the lock, before any use of it:

The Image keeps the catalog file **open**. While the descriptor is open
the file's inode number can not be given to another file, so comparing it
with the path's is sound. (Without that, a catalog replaced twice by
rename can come back under its old number: seen on ext4.)

- `stat` of the path gives the same device and inode as `fstat` of the
  Image's descriptor, and the same length as the Image's valid length:
  nothing to do. This is the whole cost of an idle observation: two calls
  and no read.
- The same file, longer: read and apply the new blocks as in steps 2 to 4,
  then `sync_data` the file once so that nothing is acted on before it is
  durable (the role `verify`'s directory sync has today).
- Another file at the path, or a shorter one: open it, load in full, sync
  the profile folder, and close the old descriptor.

When that `sync_data` fails, the Instance confirms by a compaction, as
step 5 of [Writing](#writing) does. When that fails as well, the operation
fails with the error and the Image does not advance. The Instance then
remembers that this file's sync failed: a later `sync_data` of the same
file that answers success proves nothing, so until a compaction has gone
through, every refresh of that file ends with a compaction and not with a
sync. When the cut of step
3 fails, the operation fails with the error and nothing else changes; the
next refresh meets the same bytes and tries again.

## Applying and checking a change

- The functions that prepare a change (`prepare_tab`, `prepare_move`,
  `prepare_close`, the placement and retarget modules and the rest of
  [`registry/`](../../../src/recovery/catalog/registry.rs)) read records
  through `Reader`. They keep their logic and read the Image instead of the
  file.
- A change produces operations: a put for every record it adds or replaces
  and a remove for every record it drops, plus the put of this Instance's
  receipt. A group left without Tabs is removed by the same block, as the
  rewrite does today.
- Before a block is written it is checked against the Image with it applied.
  The invariants are today's audit
  ([`audit.rs`](../../../src/recovery/catalog/audit.rs)), unchanged:
  - the first record is the `default` Session, the only one with ordinal 0
    and without a name;
  - IDs are unique across Sessions, Tabs and groups; Session ordinals and
    custom names (ignoring case) are unique; a Tab's order is unique in its
    Session; group names are unique in their Session, ignoring case; an
    Instance has one receipt;
  - `created`, `membership`, scratch `content` and receipt generations lie
    between 1 and the generation, and `created` is not after `membership`;
  - a Tab's Session exists; a Session's focus is one of its Tabs; a group
    has at least one Tab in its Session; a grouped Tab's group exists in its
    Session; a retained Recovery scratch is not pinned or grouped;
  - a named Tab's path is absolute with no NUL byte, and a saved view is
    bound to the kind of its Tab;
  - a Session has at most `TAB_LIMIT` ordinary Tabs (lifted in
    [stage 04](04_no_tab_limit.md)).
  The check looks at the records the block touches and at what refers to
  them. It may use indexes kept with the Image. A full audit still runs on
  every load and on every compaction before the rename.
- The Image keeps roughly the encoded size of the catalog in memory: about
  250 bytes per Tab. It is not charged to the document budgets.

## Writing

Under the lock, after refreshing the Image:

1. Build and check the block.
2. Check the recovery reserve as `publish` does today (`Options::reserve`).
3. Append the block with one write at the Image's valid length.
4. If the write fails, cut the file back to the valid length and report the
   error. The change was not made. If that cut fails too, **nothing is
   remembered and nothing is cut later from memory**: a write that failed
   left less than the whole block, which is an unfinished append, and the
   next refresh, by this or any Instance, cuts it by the rules of Reading.
   (A cut "from memory" at a later time could remove a block that another
   Instance has appended at that place meanwhile.)
5. `sync_data`. On success the change is made: apply it to the Image and
   answer `ChangeStatus::Committed`.

   On failure nothing is known about what reached the disk, and syncing
   again proves nothing: Linux reports a failed write-back once and then
   answers success. `0.4.0` abandons a publication whose file can not be
   synced. Here the block is already in the file, so the Instance, still
   under the lock, **confirms by a compaction**: it writes the Image with
   the change applied as a new catalog file, written and synced from
   nothing and renamed over the old one ([Compaction](#compaction)).
   - The compaction succeeds: the change is made, with the answer a
     compaction gives today (`Committed`, or `Uncertain` when only the
     sync of the folder failed).
   - It fails before its rename: the Instance cuts its block off the
     journal again and reports the error. The change was not made.
   - That cut fails too: the block stays and other Instances will read
     it. The Image takes the change, and the answer is
     `ChangeStatus::Uncertain` with the request ID. `resolve`, and every
     later operation of this Instance, first refreshes the Image and then
     tries the compaction again, before anything else; until one
     succeeds, nothing is reported as committed and nothing that the
     change replaced is reclaimed. (Never without the refresh: a
     compaction of an Image that is not current would drop what another
     Instance appended meanwhile.)
   - Every cut in this step is followed by `sync_data`. When that fails,
     the cut counts as failed.

   `unconfirmed` answers from the Image, so `transact_made` sees the
   change it is asking about.
6. Fault injection points: `IoPoint::Write` before step 3 and
   `IoPoint::Sync` before step 5. A compaction keeps `IoPoint::Publish` and
   `IoPoint::DirectorySync`.

`transact_made` in [`profile.rs`](../../../src/recovery/profile.rs) works
as today. Every change still goes through `Registry::change`.

**Receipts.** Today every rewrite drops the receipts of Instances that are
no longer running and writes this Instance's receipt last. A block does
the same: it carries a remove for each receipt of a dead Instance that the
Image still holds, and the put of its own receipt, which moves to the end
of the records like any replaced Tab. The order of records therefore
stays the one `0.4.0` produces.

## Compaction

A compaction writes the whole Image as a new file and renames it over
`catalog`, which is today's `publish`: stage file
`sessions-catalog-stage-*`, full audit, `sync_all`, rename, sync of the
profile folder, `Publication::Uncertain` when only the last step fails.
Receipts of Instances that are no longer running are dropped, as today.

| When | Written as |
| --- | --- |
| An Instance opens a profile whose catalog is at rest | `EDECAT03`, same generation, no blocks |
| The bytes after the base would exceed the larger of 1 MiB and the base's size, or the block would exceed 4 MiB | `EDECAT03` with the change applied and the next generation; the change is published by the rename instead of a block |
| The last running Instance of this profile exits normally | `EDECAT02`, same generation |

- "Last running Instance" is decided under the registry lock: no other
  folder in `instances/` has a locked `lease`.
- At exit an Instance waits up to one second for the registry lock (today
  `Drop for Registry` only tries once). Without the lock it leaves its
  folder for the next sweep and the catalog in journal mode. So "at rest
  after a normal quit" holds when the last Instance got the lock; several
  Instances ending in the same second, and a run in which the editor
  thread is given only its 250 ms to end (Stdin or lost output,
  [`runtime.rs`](../../../src/runtime.rs)), can leave journal mode behind.
  The next 0.5.0 start and quit puts that right.
- An Instance that finds an at-rest catalog under the lock while it is
  running (identity changed, magic `EDECAT02`) converts it again.
- After a crash the catalog stays in journal mode. The next 0.5.0 start
  loads it, cuts a torn tail and carries on.

## Older versions

- **Marker.** Every 0.5.0 Instance creates the file
  `instances/<id>/format` containing `3` and a line feed, after its `lease`
  and before it releases the registry lock. The sweep of
  [stage 01](01_working_files.md#removal) already removes a dead
  Instance's folder with everything in it and without following links,
  so `format` and a `state` file that a crash left half written go with
  it. At exit stage 01 removes only `work`, `state`, `lease` and the
  empty folder. This stage adds `format` to what
  `maintenance::remove_instance` removes, at exit and for a dead
  Instance, so that the folder is empty when its `remove_dir` runs.
- **Refusing to start beside an older ede.** Under the registry lock, before
  the catalog is touched, the Instance looks at every other folder in
  `instances/`. One with a locked `lease` and no `format` file, or a number
  below 3, is a running older ede. Startup stops with `Recovery profile at
  ROOT is unusable: Quit the older ede that is using this profile, then
  start ede again`. Nothing is written, and the Instance's own folder is
  removed again.
- **An older ede started while 0.5.0 runs** finds `EDECAT03` and stops with
  its own `Unsupported recovery catalog; existing data retained`. It writes
  nothing.
- **At rest** the catalog is a valid `EDECAT02` file with today's record
  kinds, so 0.4.x opens it. 0.4.x refuses it by its own checks when a
  Session has more than 150 ordinary Tabs (`Session has too many ordinary
  tabs`, after stage 04) or when it holds a record kind that 0.4.x does not
  know (`Unknown session record kind`, after stage 07).
- The legacy migration (`migrate`) is unchanged; its result is converted
  like any at-rest catalog.

## README

Where the README describes upgrading:

- Quit ede 0.4.x and older before you start 0.5.0. While one is running
  with the same profile, 0.5.0 does not start and says so.
- While 0.5.0 runs, and after it crashed until it has been started and quit
  once, older versions refuse the profile with `Unsupported recovery
  catalog` and leave the data in place.

## Acceptance and checks

| Check | Criterion |
| --- | --- |
| C1 | Every kind of change (`Change` in `registry.rs`: new, close, move, views, place, dissolve, group rename, group view, retarget, Session create, rename, close, folder panel) applied through the journal gives the same records, in the same order, as 0.4.0's rewrite gives for the same sequence, also when the catalog holds receipts of Instances that are no longer running. The existing catalog tests pass unchanged against the new store. |
| C2 | For a sequence of at least 50 mixed changes, the file is cut at every byte position inside each newly appended block and loaded. Every cut gives exactly the state before that change, with the file cut back to the previous block's end; the complete block gives the state after. No cut gives an error or any other state. |
| C3 | **Unfinished or damaged.** In the last block, each single byte is changed in turn, the header's bytes included: the load gives the state before that change and cuts the block. A tail of zeros is cut, and so is a tail whose first part is zeros and whose rest is the later part of a block. In **every** block that is not the last, each single byte is changed in turn, the header's bytes included: every case is refused as damage with the file left untouched (a run over all bytes of a journal of 50 blocks; none is cut). An unreadable tail of more than 4 MiB plus 12 bytes is refused. Also refused: a complete block with a generation that does not follow, a complete block holding a record of an unknown kind, and a complete block whose operations do not apply. A changed byte in the header, or one in the base that breaks a record or an invariant, is refused with the existing texts. In every refused case no object of the recovery store is removed. |
| C4 | **Failed writes.** A write that fails part way (`IoPoint::Write`, and a short write through the fault injector) leaves the file at its old length and the change unmade. With the cut failing as well, and two `Registry` values A and B on the profile: A's write and cut fail; B's next change cuts the leftover and appends its block; A's following operations leave B's block in place, and both end with the same Image and all of B's changes. **Failed syncs.** With `sync_data` failing once and then answering success, as Linux does: the change is confirmed by a compaction (the catalog is a new file) and answers committed, and a restart finds it. With the compaction failing too: the block is cut off, the change is reported as failed, and a restart does not find it. With the compaction failing and the cut succeeding but its sync failing, and with the compaction and the cut failing: `Uncertain`, the Image holds the change, `unconfirmed` reports it, nothing it replaced is reclaimed, and `resolve` answers committed only after a compaction went through. With two `Registry` values in that state: A is uncertain, B appends a change, A resolves; B's change is in both Images and in the file. In no case is a change reported as committed and then absent after a restart. A refresh whose sync fails does the same and does not advance when the compaction fails; when the next refresh's `sync_data` answers success, the Image still does not advance until a compaction went through. |
| C5 | Two Instances (two `Registry` values on one profile, on their own threads, released together by a barrier) each make 500 changes. Both end with the same Image, all 1,000 changes are there, generations are consecutive, and each Instance observed every generation of the other in order. |
| C6 | A compaction by one Instance while another holds an older Image: the other's next observation loads the new file and sees every change. A compaction killed before its rename leaves the old catalog valid, and the stage file is swept at the next start. A compaction whose folder sync fails answers `Uncertain` and resolves as today. |
| C7 | With five Sessions of 2,000 Tabs: adding a Tab grows the file by no more than the Tab's record, its Session's record (which the change rewrites because `membership` changes; a folder Session's can be tens of KiB), the receipt's put and 64 bytes; over 1,000 such changes no full load happens (a test counter); the median time of one change in a release build is under 20 ms on the Linux CI runner. The numbers for 150, 2,000 and 10,000 Tabs are recorded. |
| C8 | An idle Instance's observation does one `stat` and one `fstat` and no read (a test counter) while the catalog does not change. While an Instance holds its Image, the catalog is replaced by rename twice by a second `Registry`, with files of the same length: the Instance's next read shows the new content. |
| C9 | A catalog file written by ede 0.4.0 (a fixture checked in under `fixtures/`, with Sessions, a folder Session, pins, groups, scratches, a remote row with a cache, and receipts) is opened, converted to journal mode and, with no change made, written at rest on exit. The result is byte for byte the fixture, except that receipts of Instances that are not running are gone. |
| C10 | After a clean quit of the last Instance, in which it got the registry lock, the catalog's magic is `EDECAT02` and it passes the `EDECAT02` reader and audit. After a quit of one of two Instances it is still `EDECAT03`. After SIGKILL of the only Instance it is `EDECAT03`, and the next start shows every change that was acknowledged before the kill. |
| C11 | With a locked `lease` in an `instances/` folder that has no `format` file, startup stops with the message above, the catalog's bytes are unchanged, and no new folder is left in `instances/`. The same folder with its `lease` unlocked does not stop startup. |
| C12 | The 0.4.0 reader (today's `Reader::open`, kept as it is for at-rest files) refuses an `EDECAT03` file with `Unsupported session catalog`, and `upgrade_locked` of 0.4.0 refuses it before creating or removing anything. Checked with a frozen copy of the two 0.4.0 functions under `#[cfg(test)]`. |
| C13 | A terminal test with two real ede processes on one profile: a Tab opened in one appears in the other within the existing budget; both quit; the catalog is at rest. |
| Regression | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`, the ignored tmux tests as CI runs them, and the CI benchmarks. |

Mutation checks:

- With the CRC comparison removed, C3 fails.
- With the cut-back of a torn tail removed, C2 fails for the change after
  the cut (a block is appended behind garbage).
- With the generation check of a block removed, a test that appends a
  replayed older block fails.
- With a complete block that fails to apply cut instead of refused, C3
  fails.
- With the Image's descriptor closed between refreshes and the identity
  taken from the path alone, C8's replace-twice case fails on ext4, which
  gives the number out again at once (199 of 200 rounds in a trial). On a
  file system that does not (tmpfs), the check is recorded as not
  reproducible there.
- With the search for a complete block behind unreadable bytes removed,
  C3's run over the earlier blocks fails: blocks are cut.
- With a failed cut retried later from memory, C4's two-Registry case
  fails: B's block is gone.
- With a failed sync answered by syncing again, C4's "once, then success"
  case reports committed without a new file.
- With step 5's `sync_data` removed, C4's failed-sync case fails.
- With the per-block invariant check removed, a test that asks for a Tab
  with a duplicate order fails at the load instead of at the change.
- With the older-Instance check removed, C11 fails.
- With the at-rest compaction on exit removed, C9 and C10 fail.

## For later stages

- [Stage 04](04_no_tab_limit.md) removes the `TAB_LIMIT` invariant.
- [Stage 07](07_server_files.md) adds record kinds. They are written only
  for Sessions on a server, as kind 4 is written only for folder Sessions
  and kinds 5 and 6 only where pins or groups exist.

## Validation record

Status: pending. Design draft; no check has been run.
