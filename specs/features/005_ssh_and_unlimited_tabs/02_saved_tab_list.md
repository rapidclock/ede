# 02 — Saved Tab list

Stage version `0.5.0-dev.2`. Base `feat/ssh-and-unlimited-tabs` with stage 01
merged. Implementation branch `stage/saved_tab_list`.

## Outcome

Nothing changes on screen. The profile's `catalog` file, which holds every
Session with its Tabs, pins and groups, is no longer rewritten in full for
each change. While ede 0.5.0 runs, a change appends one small checked block.
What a change writes and reads back no longer grows with the number of
Tabs. Preparing a change still looks through the records in memory, so a
small part of its time does.

Measured on 0.4.0 (release build, Linux, 4 cores): adding one Tab takes
1.6 ms with 150 Tabs in the profile, 28 ms with 2,000 and 570 ms with five
Sessions of 2,000. The rewrite and its audit, which rereads the file once
per 128 records, are the cause. With this stage: 0.13 ms, 0.17 ms and
0.36 ms ([Validation record](#validation-record)).

Two rules that the user approved depend on this stage:

- ede 0.5.0 does not start while an older ede has the same profile open, and
  says to quit that one first.
- ede 0.4.x refuses a profile that has a Session with more than 150 Tabs or
  a Session on a server, and leaves the data in place. A profile that has
  neither still opens in 0.4.x once every 0.5.0 Instance has quit.

## Terms

- **Image.** An Instance's in-memory copy of all catalog records, with its
  generation, the open file it was read from, that file's valid length,
  and a note of what the disk has not confirmed yet
  ([Confirming](#confirming)).
- **Base.** The complete set of records at the start of a catalog file.
- **Block.** One change, appended after the base.
- **Compaction.** Writing the whole Image as a new file that takes the
  catalog's place ([Compaction](#compaction)).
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
  keeps its position among the records. A replaced Tab, group or receipt
  moves to the end, and so does every added record. This is the order
  0.4.0's rewrite produces, which keeps a Session's record ahead of its
  Tabs and the `default` Session first.
- **Remove** of a record that is not there does not apply: the block is
  refused.
- L is at most 4 MiB, so a block is at most 4 MiB plus 12 bytes. A change
  that needs more is published as a compaction (below).
- Limits of `EDECAT02` stay: a record is at most 64 KiB.
- The bytes are built and read in
  [`journal.rs`](../../../src/recovery/catalog/journal.rs).

## Reading

Every read and write of the catalog happens under the registry lock
(`registry.lock`), including the 250 ms observation of each Instance. One
reader does not take it in 0.4.0, `Registry::unconfirmed` (used by
`transact_made`); from this stage it does. The rules below rely on the
lock.

The Image ([`image.rs`](../../../src/recovery/catalog/image.rs)) sits
behind a mutex inside `Registry`, because many readers take `&self`
(`snapshot`, `page`, `dead_stream`, `created_at`, `close_survey`,
`unconfirmed` and others) and each must be able to refresh it.

**Loading** (a full read), under the lock:

1. Read the magic. `EDECAT02`: read and audit as 0.4.0 does; this is the
   base and there are no blocks. `EDECAT03`: check the header's CRC, that
   `40 + B` is within the file, and that exactly N records fill B bytes;
   audit the base as a whole. Any other magic is refused: at a start as
   in 0.4.0 (`Unsupported recovery catalog; existing data retained`), and
   in a file that a running Instance meets with `Unsupported session
   catalog`.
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
     lock cuts the file at P (`set_len`). No error is reported, because a
     change whose block did not reach the disk whole was never
     acknowledged. The cut has no sync of its own: the file is synced
     right after it, with what was read (Refreshing, below).
4. **Damage** is refused with the file left as it is: a base that fails
   its checks; a complete block whose generation does not follow, or whose
   operations do not decode (for example a record kind this ede does not
   know) or do not apply; and the two cases of step 3. Startup, or the
   operation, stops with the existing texts (`Recovery catalog is damaged
   or truncated; existing data retained`, `Invalid session catalog
   record`, `Unknown session record kind`, `Duplicate session catalog
   metadata`, `Session catalog has an invalid reference`, and the others).
   A start that is refused removes nothing from the profile, because the
   sweep runs only after the catalog was read.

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
  Image's descriptor and the same length as the Image's valid length, and
  no sync of this file has failed: nothing to do. This is the whole cost
  of an idle observation: two calls and no read.
- The same file, longer, in journal mode, and no sync of it has failed:
  read and apply the new blocks as in steps 2 to 4. After an error the
  Image has the blocks before the one that failed, and the next refresh
  meets the rest again.
- Anything else (another file at the path, a shorter one, or the same
  file after a sync of it has failed): open the path, load it in full
  and close the old descriptor. The file's name in the profile folder is
  then not confirmed. When the new file is at rest, it is converted
  ([Compaction](#compaction)).

**Whatever was read is synced at once**, under the same lock, also when
the operation only looks: `sync_data` after new blocks and after a full
load, because an Instance may have ended between its append and its sync.
When the sync fails, the Image notes that a sync of this file has failed.
So at the end of every lock period the contents are either confirmed or
marked in this way. There is no third state.

**After a failed sync the file is read again.** A file whose sync failed
may stop returning what the disk did not take. Another Instance then sees
an unfinished append, cuts it and puts its own block in the place. So an
Image whose sync has failed is good only while the lock is held. The next
refresh loads the file in full, and what the file has counts, not the
Image's copy or its place in the file. The mark stays through the load;
only a compaction removes it.

When the cut of step 3 fails, the operation fails with the error and
nothing else changes; the next refresh meets the same bytes and tries
again.

### Confirming

Every operation that does something with the catalog's contents confirms
first, under the same lock as its refresh:

1. A sync of the file has failed: a compaction. A later `sync_data` that
   answers success proves nothing, because Linux reports a failed
   write-back once. Every confirmation of that file is a compaction until
   one has gone through. When the compaction fails, or only its sync of
   the folder fails, the operation fails with the error.
2. Otherwise, name not confirmed (after a full load, or after a
   compaction whose sync of the folder failed): sync the profile folder,
   the role `verify`'s directory sync has in 0.4.0.

Until the confirmation has succeeded, nothing is prepared from the Image,
nothing is shown from it as a new state, no object of the recovery store
is reclaimed and no change is reported as committed.

Operations that only look refresh, which includes the sync of what they
read, and do not confirm: `unconfirmed` (what became of this Instance's
own request), and `created_at`, `departed`, `dead_stream` and
`relocated`, which did not sync the folder in 0.4.0 either. In
[`registry.rs`](../../../src/recovery/catalog/registry.rs) the two forms
are `Catalog::observe` (refresh) and `Catalog::verify` (refresh and
confirm).

The 250 ms observation first ends this Instance's open change
([A change that the file has lost](#a-change-that-the-file-has-lost)).
Then `snapshot` confirms when it finds a new generation, and also when
it finds none but the Image is not confirmed. So an idle Instance whose
catalog is not confirmed tries again at each look. An error of either
step shows as `Session refresh failed: ...`, as a failed sync of the
folder did in 0.4.0.

## Applying and checking a change

- The functions that prepare a change (`prepare_tab`, `prepare_move`,
  `prepare_close`, the placement and retarget modules and the rest of
  [`registry/`](../../../src/recovery/catalog/registry.rs)) keep their
  logic and read the Image's records (`Records` in
  [`records.rs`](../../../src/recovery/catalog/records.rs)) instead of the
  file. A `Reader` of the file exists only in tests.
- A change produces operations: a put for every record it adds or replaces
  and a remove for every record it drops, plus the put of this Instance's
  receipt. A group left without Tabs is removed by the same block, as
  0.4.0's rewrite does. The operations of a block come in this order,
  which gives the records the order of 0.4.0's rewrite: removes of Tabs,
  of groups left without Tabs and of a closed Session; puts of Sessions,
  then groups, then Tabs; removes of receipts of Instances that no longer
  run; the put of the Instance's own receipt.
- Before a block is written it is checked against the Image with it applied.
  A change that breaks a rule is refused and leaves the Image as it was.
  The invariants are those of 0.4.0's audit, unchanged; they now live in
  `records.rs`:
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
  The check looks at the records the block touches, in the state before
  and after the change, and at what refers to them. It uses indexes and
  counts kept with the Image (records by ID, receipts by Instance, the uses
  of each ordinal, name, Tab order and group name, the Tabs of each Session
  and of each group). A block read from the file is checked in the same
  way. A full audit still runs on the base at every load and on the whole
  new file at every compaction before the rename.
- The full audit is one pass over the records in memory. (0.4.0 reread the
  file once per 128 records.)
  [`audit.rs`](../../../src/recovery/catalog/audit.rs) keeps the check of
  a whole file before it is put in place, and that of a legacy catalog.
- The Image costs about 760 bytes of memory per Tab, for a record of 105
  bytes in the file: the records in decoded form and the indexes. With
  10,000 Tabs that is about 8 MB. It is not charged to the document
  budgets.

## Writing

Under the lock, after refreshing and confirming the Image:

1. Build the block and apply it to the Image's records, with the check
   above. The Image applies what it decodes from the encoded block, so
   that it holds exactly what another Instance will read. Whenever a later
   step reports that the change was not made, the records and the
   generation are put back.
2. Check the recovery reserve (`Options::reserve`): the disk must have
   room for the block and as much again, at least 1 MiB
   ([stage 01](01_working_files.md#disk-space)). 0.4.0 asked for 128 KiB
   and 512 MiB.
3. When the catalog is at rest, the block is too long or the journal would
   get too long ([Compaction](#compaction)), the change is published by a
   compaction and the steps below do not run.
4. Append the block with one write at the Image's valid length.
5. If the write fails, cut the file back to the valid length and report the
   error. The change was not made. If that cut fails too, **nothing is
   remembered and nothing is cut later from memory**: a write that failed
   left less than the whole block, which is an unfinished append, and the
   next refresh, by this or any Instance, cuts it by the rules of Reading.
   (A cut "from memory" at a later time could remove a block that another
   Instance has appended at that place meanwhile.)
6. `sync_data`. On success the change is made: the valid length grows by
   the block and the answer is `ChangeStatus::Committed`.

   On failure nothing is known about what reached the disk, and syncing
   again proves nothing: Linux reports a failed write-back once and then
   answers success. `0.4.0` abandons a publication whose file can not be
   synced. Here the block is already in the file, so the Instance, still
   under the lock, **confirms by a compaction**: it writes the Image with
   the change applied as a new catalog file, written and synced from
   nothing and renamed over the old one.
   - The compaction succeeds: the change is made, with the answer a
     compaction gives (`Committed`, or `Uncertain` when only the sync of
     the folder failed).
   - It fails (always before its rename): the Instance takes its block
     back. It cuts the file to the valid length and calls `sync_data`.
     Both succeed: the error of the first sync is reported and the change
     was not made.
   - The cut fails: the block stays and other Instances will read it. The
     Image keeps the change, and the answer is `ChangeStatus::Uncertain`
     with the request ID.
   - The cut succeeds but its sync fails: the file no longer has the
     block, but the disk may, and another Instance would append a block
     with the same generation at that place. So the block is **written
     back** at its place. Then the file, the Image and the answer agree,
     and the answer is `Uncertain` as when the cut fails.
   - Even that write fails: the file is cut once more, the error of the
     first sync is reported and the change was not made. Because the
     write failed, at most a part of the block is left when this cut
     fails too, and the next reader cuts it by the rules of Reading. The
     disk may hold the whole block until the compaction.

   In the last three cases the Image notes its file as one whose sync
   failed. So `resolve`, every later operation of this Instance and its
   idle look load the file again and confirm by a compaction before
   anything else ([Reading](#reading), [Confirming](#confirming)). Until
   a compaction succeeds, nothing is reported as committed and nothing
   that the change replaced is reclaimed. (Never a compaction without
   the refresh: it would drop what another Instance appended meanwhile.)

   While the catalog has the receipt of an open change, `unconfirmed`
   answers its generation without confirming, so `transact_made` sees
   the change it is asking about.
7. Fault injection points. `IoPoint::Write` and `IoPoint::Sync` belong to
   the writer of scratch objects and are not used here. `IoPoint::Publish`
   is checked before the append of step 4 and before the rename of a
   compaction, and `IoPoint::DirectorySync` before a sync of the profile
   folder, so tests that stop or hold a publication work as before. Four
   points exist in test builds only: `JournalWrite` (the append of step 4
   and the writing back of step 6; the injected failure writes the first
   half of the block, as a full disk does), `JournalSync` (every
   `sync_data` of the catalog), `JournalCut` (every cut of a block that
   this Instance appended, the last one of step 6 included) and
   `CatalogLook` (a confirmation: something is about to be done with what
   the catalog has). A test that wants a change to stay unconfirmed must
   fail both `JournalSync` and `DirectorySync`
   (`IoPoint::confirms_catalog`).

### A change that the file has lost

A change that answered `Uncertain` is open until a confirmed catalog has
its receipt. When the refreshed catalog does not have the receipt, the
change **was not made**: the disk did not keep the block, and no Instance
has it.

- `resolve` reports `The disk did not keep the change`. The request is no
  longer pending, and what the change would have replaced stays in use.
- `unconfirmed` answers no and ends the request in the same way.
- The same request can be made again, and is then a new change.
- When another change comes first, `transact_request` ends the lost one
  and fails once with `The disk did not keep an earlier change. Try
  again.` The next attempt goes through.
- Closing a Session, moving Tabs and a scratch checkpoint wait for their
  open change. The wait ends then: the Session is not closed and the Tabs
  are not moved, each with the error above, and the checkpoint is made
  again at the next interval, with the message `Scratch checkpoint
  failed: The disk did not keep the change`.

**Changes reported as made.** The other changes go through
`transact_made` in [`profile.rs`](../../../src/recovery/profile.rs),
which answers an open change as made, with the sync's error: every
Instance reads it by then. Where the user did it, the notice says so, for
example `Opened a tab. Not confirmed on disk yet: ...`. Such a change
does not wait for the next change. The 250 ms observation of its
Instance ends it first (`settle` in `profile.rs`, a `resolve`), and so
does `transact_request` before a new change. A change that its maker
waits for (a scratch checkpoint, a Save As that could not be read back)
is left to the maker.

When the file has lost the change, the same observation reads the catalog
without it and the screen follows: an opened Tab goes, a closed Tab is
there again, a Session's name, pins and groups are as before, and a
scratch that Save As gave a name is a scratch again, beside the file that
was written. The user is told once: `The disk did not keep the last
change to Tabs or Sessions`. The notice also follows a lost change that
was made without a word (the views of Tabs, a folder panel), so it does
not say that something was undone.

**A renamed file or folder** keeps its new name on disk whatever becomes
of the change, and without the change every Tab inside would name a path
that does not exist. The Registry remembers the paths while the change is
open (`stand_by_rename`). When the file has lost it, `settle` makes it
again as a new change (`repeat_rename` in
[`registry/retarget.rs`](../../../src/recovery/catalog/registry/retarget.rs)),
with no notice.

- Only a pair of paths whose old path is missing and whose new path
  exists is made again. When none is left (the entry was renamed again,
  or back), or a Tab has the new path, or the change is refused as
  invalid, the rename is given up: the Tabs keep the old path and the
  notice above is shown.
- After any other error (the disk refuses again, another Instance saves
  a file inside) the rename still stands. It is tried again at each
  observation and before each change of this Instance, which fails with
  that error until then.
- The check before a rename settles first too: the next rename needs the
  paths that the first one left.

Every change still goes through `Registry::change`.

**Receipts.** In 0.4.0 every rewrite drops the receipts of Instances that
are no longer running and writes this Instance's receipt last. A block
does the same: it carries a remove for each receipt of a dead Instance
that the Image still holds, and the put of its own receipt, which moves to
the end of the records like any replaced Tab. The order of records
therefore stays the one `0.4.0` produces. In test builds with debug
assertions every published change is compared, record by record, with
what 0.4.0's rewrite gives for it (`rewritten` in
[`registry/ede_0_4.rs`](../../../src/recovery/catalog/registry/ede_0_4.rs)).

## Compaction

A compaction writes the whole Image as a new file and renames it over
`catalog`, as 0.4.0's `publish` does: stage file
`sessions-catalog-stage-*`, full audit of the stage file, `sync_all`,
rename, sync of the profile folder, `Publication::Uncertain` when only the
last step fails. Receipts of Instances that are no longer running are
dropped, as in 0.4.0. The Image then holds the new file, with nothing
unconfirmed but, after `Uncertain`, its name. A compaction does not check
the recovery reserve itself; a change has passed the check of step 2
before.

| When | Written as |
| --- | --- |
| An Instance opens a profile whose catalog is at rest | `EDECAT03`, same generation, no blocks |
| With the block, the bytes after the base would exceed the larger of 1 MiB and the base (its 40 bytes of header included), or the block would exceed 4 MiB plus 12 bytes | `EDECAT03` with the change applied and the next generation; the change is published by the rename instead of a block |
| A change is made while the Image's file is at rest | The same |
| A `sync_data` of the catalog has failed ([Confirming](#confirming), [Writing](#writing)) | The form that the file has (an older ede may be reading one at rest), the Image's generation |
| The last running Instance of this profile exits normally | `EDECAT02`, same generation |

- **The conversion to journal mode must not stop a start.** 0.4.0 wrote
  nothing at a start, so it starts with less than the reserve free and on
  a full disk. The conversion at a start, and that of an at-rest catalog
  met while running, therefore does not check the reserve, and its failure
  is ignored: the at-rest Image is usable as it is. The first change then
  goes through step 3 of Writing, which writes journal mode with the
  change in it. A profile without a catalog still needs the reserve for
  its first one, as in 0.4.0.
- **No journal mode beside an older ede.** After a failed conversion the
  catalog is at rest while this Instance runs, and an older ede can start.
  The first change would take the catalog away from it. So every
  compaction from the at-rest form to journal mode first makes the check
  of [Older versions](#older-versions). While an older ede runs, the
  catalog stays at rest: a conversion at a refresh is left out silently,
  and a change is not made and fails with `Quit the older ede that is
  using this profile, then start ede again`. What the older ede writes
  is read like any new file.
- At a start the order is: the check for an older ede, the load with its
  sync, the Instance's folder with `lease`, `format` and `work`, the
  conversion, the confirmation, the sweep. From the conversion on, older
  versions refuse the catalog. A start whose confirmation fails stops:
  nothing is swept and its folder is removed again.
- "Last running Instance" is decided under the registry lock: no other
  folder in `instances/` has a locked `lease`. An entry there that can not
  be examined counts as a running Instance.
- Putting the catalog to rest does not check the reserve, and its failure
  is ignored: the catalog stays in journal mode. Nothing is written when
  the Image's file is at rest and no sync of it has failed. Whether its
  name is confirmed does not matter here, because nothing is done on the
  strength of it.
- At exit an Instance waits up to one second for the registry lock, trying
  every 5 ms (0.4.0's `Drop for Registry` only tries once). Without the
  lock it leaves its folder for the next sweep and the catalog in journal
  mode. So "at rest after a normal quit" holds when the last Instance got
  the lock; several Instances ending in the same second, and a run in
  which the editor thread is given only its 250 ms to end (Stdin or lost
  output, [`runtime.rs`](../../../src/runtime.rs)), can leave journal mode
  behind. The next 0.5.0 start and quit puts that right.
- After a panic while the Instance held its Image, the exit does not
  write the catalog, because the memory may be half changed, and does not
  panic a second time. Its folder is removed as always.
- An Instance that finds an at-rest catalog under the lock while it is
  running (identity changed, magic `EDECAT02`) converts it again, unless
  an older ede runs.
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
  the catalog is touched and before the Instance's own folder is made, the
  Instance looks at every folder in `instances/`. One with a locked `lease`
  and no `format` file, or a `format` that is not a number of 3 or more,
  is a running older ede. Startup stops with `Recovery profile at ROOT is
  unusable: Quit the older ede that is using this profile, then start ede
  again`. Nothing is written to the catalog and no folder is left in
  `instances/`. An entry whose name is not an Instance's ID, or whose
  `lease` can not be examined, does not stop the start.
- **An older ede started while 0.5.0 runs** finds `EDECAT03` and stops with
  its own `Unsupported recovery catalog; existing data retained`. It writes
  nothing. Only when the conversion could not be made is the catalog still
  at rest; then the older ede starts, and 0.5.0 leaves the catalog at rest
  as long as that one runs ([Compaction](#compaction)).
- **At rest** the catalog is a valid `EDECAT02` file with today's record
  kinds, so 0.4.x opens it. 0.4.x refuses it by its own checks when a
  Session has more than 150 ordinary Tabs (`Session has too many ordinary
  tabs`, after stage 04) or when it holds a record kind that 0.4.x does not
  know (`Unknown session record kind`, after stage 07).
- The legacy migration (`migrate`) is unchanged; its result is converted
  like any at-rest catalog.

## README

Where the README describes upgrading:

- Quit every window of the older version first. 0.5.0 does not start while
  ede 0.4.x or older has the same profile open, and says so.
- While 0.5.0 runs, older versions refuse the profile with `Unsupported
  recovery catalog` and leave the data in place. They open it again once
  every 0.5.0 window has quit; after a crash, once 0.5.0 has been started
  and quit again.
- The older text that allowed a running 0.3.x window beside the new
  version under conditions is removed, because 0.5.0 does not start beside
  an older version at all. What 0.3.x refuses to open (pins, groups, more
  than 64 Tabs in a Session) stays.

## Acceptance and checks

Tests are in
[`registry/store_tests.rs`](../../../src/recovery/catalog/registry/store_tests.rs)
unless a file is named.

| Check | Criterion |
| --- | --- |
| C1 | Every kind of change (`Change` in `registry.rs`: new, close, move, views, place, dissolve, group rename, group view, retarget, Session create, rename, close, folder panel) applied through the journal gives the same records, in the same order, as 0.4.0's rewrite gives for the same sequence, also when the catalog holds receipts of Instances that are no longer running. Checked for **every** change that any test publishes: in test builds with debug assertions `Registry::change` compares the Image after the change with `ede_0_4::rewritten`, record by record. `history` in `store_tests.rs` makes changes of every kind, with a dead Instance's receipt in each round. The catalog tests of 0.4.0 pass against the new store with the adaptations listed under [Implementation notes and amendments](#implementation-notes-and-amendments); no assertion about a user's data was weakened. |
| C2 | `a_change_that_was_cut_off_was_not_made`: for a sequence of more than 50 mixed changes, each change's block is put behind a base that holds the state before it, and the file is cut at every byte position inside the block and loaded. Every cut gives exactly the state before that change, with the file cut back to the block's start; the complete block gives the state after. No cut gives an error or any other state. After a cut in the middle of each block, a start and a change put the new block where the cut one was. The complete journal is loaded once and gives the last state. (A base per case instead of the whole journal: the run takes 6 s instead of 50 s in a debug build.) |
| C3 | **Unfinished or damaged.** `damage_in_front_of_a_change_is_refused`, over a journal of more than 50 blocks, each case with a base for the state before the block and all later blocks behind it: in the last block each single byte is changed in turn, the header's bytes included, and the load gives the state before that change and cuts the block; in **every** block that is not the last each single byte is changed in turn, and every case is refused as damage with the file left untouched (none is cut). `only_what_an_append_can_leave_is_cut_off`: tails of 1, 12, 4,096 and 4 MiB zeros are cut, and so are an unreadable tail of exactly 4 MiB plus 12 bytes and a last block whose first half is zeros; an unreadable tail of one byte more is refused. Also refused, each with its text and the file untouched: the last block appended a second time and a block that skips a generation (damaged), a block that removes a Tab that is not there (invalid reference), a block holding a record of an unknown kind (`Unknown session record kind`), and blocks that put a second `default` Session or a Session name twice. `a_damaged_base_is_refused`: each changed byte of the 40-byte header and a base cut at any length are refused; a changed byte inside the base's records is read or refused (not every byte has a check, as in 0.4.0), and the file stays as it is either way. A start that is refused for a changed byte in a block removes no object of the recovery store (one case); the same start with only the last byte of the file changed cuts that block, goes on and sweeps. |
| C4 | **Failed writes.** `a_failed_append_leaves_nothing`: a write that fails after half of the block (`JournalWrite`) leaves the file's bytes as they were and the change unmade. With the cut failing as well (`JournalCut`), and two `Registry` values A and B on the profile: A's write and cut fail; B's next change cuts the leftover and appends its block; A's following operations leave B's block in place, and both end with the same Image and all of B's changes. **Failed syncs.** `a_failed_sync_is_answered_with_a_new_file`: with `sync_data` failing once (`JournalSync`), the change is confirmed by a compaction (the catalog is a new file) and answers committed, and the file holds it. With the compaction failing too: the block is cut off, the change is reported as failed with the sync's error, the file's bytes are as before and nothing is pending. `a_change_that_cannot_be_taken_back_stays_open`, once with the compaction and the cut failing and once with the compaction failing and the cut's sync failing (the block is written back): `Uncertain`, the Image holds the change, `unconfirmed` reports it, the scratch object it replaced is still there, B appends a change behind it, a `resolve` whose compaction fails leaves all that as it is, and the next `resolve` answers the generation after a compaction, reclaims the object and leaves B's change in both Images and in the file. In no case is a change reported as committed and then absent from the file. **Refresh.** `a_change_of_another_instance_is_confirmed_before_it_is_used`: when the sync of what another Instance appended fails and the compaction fails, the operation fails; the next one, although a `sync_data` would now answer success, fails again while the compaction fails; the third confirms by one compaction. The second and the third load the file in full, because what was read before the sync failed proves nothing. **Lost changes.** `a_change_that_the_file_loses_was_not_made`, with three Instances: the bytes of an open change become zeros, and another Instance's change (shorter, as long, longer) goes in the place. The Instance that had only read the first change and the one that had made it both keep the other's change; the lost request answers `The disk did not keep the change` and is not pending, the object it would have replaced is there, and the same request made again is committed. `an_open_change_ends_when_the_file_has_lost_it`: after a `resolve` the next change goes through; with another change first, that one fails once with `The disk did not keep an earlier change. Try again.` and goes through when repeated; the same request made again first is a new change, committed, and nothing is pending. `a_rename_that_stands_is_told_again`: a rename's open change is lost. With the paths as the rename left them and the disk refusing the second attempt too, `settle` fails and the rename still stands; the next `settle` answers kept and the Tab has the new path. With the entry renamed back, or a Tab of another Instance at the new path, `settle` answers once that the change was not kept, nothing stands any more and the Tab has the old path. `a_change_that_cannot_be_put_back_was_not_made`: with the writing back of step 6 failing, once with its last cut failing too (half a block is left), the change fails with the sync's error and nothing is pending; the next idle look, which finds no new generation, writes a new file without the change. In the editor, with a disk that forgets one change (`ForgetfulDisk` in `src/test_support.rs`): `a_close_that_the_disk_did_not_keep_is_refused` (`editor/shared/closing.rs`): the Session and its text stay, the error is reported, and a second close works. `a_move_that_the_disk_did_not_keep_is_refused` (`editor/shared/movement.rs`): the Tab stays where it was with its text and can be moved again. `a_checkpoint_that_the_disk_did_not_keep_is_made_again` (`editor/shared/checkpoint.rs`): the message is shown, the text stays, the next checkpoint stores it and a second Instance reads it. `a_tab_that_the_disk_did_not_keep_goes_with_a_notice` (`editor/shared/checkpoint.rs`): a new Tab is shown with `Opened a tab. Not confirmed on disk yet: ...` and goes without anything being asked; a closed one, told in the same way, comes back; the only other notice is `The disk did not keep the last change to Tabs or Sessions`, and a new Tab can be opened again. `a_rename_that_the_disk_did_not_keep_is_told_again` (`editor/shared/entries.rs`): a folder with an open, edited file is renamed and the change is lost. With nothing asked, the Tab's row, a second Instance and a new one have the new path, a save writes there, and that notice is not shown. In a second case another rename of the folder follows at once: it is refused once, while the disk still refuses, then goes through, and the Tab follows to the last name. **As in 0.4.0.** With the folder's sync failing as well, a change stays `Uncertain` and resolves as in 0.4.0 (`uncertain_receipt_survives_a_peer_commit_and_completes_once` and the other tests of `catalog/tests.rs` whose injectors fail `JournalSync` and `DirectorySync`). |
| C5 | `instances_at_the_same_time_see_each_others_changes_in_order`: two Instances (two `Registry` values on one profile, on their own threads, released together by a barrier) each make 500 changes. Both end with the same Image, all 1,000 changes are there, generations are consecutive, each Instance read every generation of the other as a block, once and in order, and neither made a full load. |
| C6 | `a_new_file_is_noticed`: a compaction by one Instance while another holds an older Image: the other's next look loads the new file (one full load) and sees every change, also one appended behind the new base. `a_long_journal_is_written_anew`: the change that would take the journal past 1 MiB is published by a compaction, and another Instance follows. `profile_process_death_during_checkpoint_keeps_a_complete_catalog` (`catalog/tests.rs`), point "stage": an Instance killed while it puts the catalog to rest, before the rename, leaves the old catalog valid with every change, and the stage file is swept at the next start; points "journal" (before the block's sync) and "quit" (after the rename) leave a complete catalog too. |
| C7 | `a_change_appends_only_itself`: adding a Tab leaves the bytes before it as they were and grows the file by no more than the Tab's record, its Session's record (which the change rewrites because `membership` changes; a folder Session's can be tens of KiB), the receipt's put and 64 bytes; another Instance reads one block for it and makes no full load. `changes_cost_the_same_with_many_tabs` (ignored; release build; the CI step "Measure changes of the saved tab list"): with about 150, 2,000 and 10,000 Tabs in the profile, over 500 rounds of adding a Tab and removing it (1,000 changes) no full load happens, and the median time of one change is under 20 ms. The numbers are recorded. **The Tabs are spread over as many Sessions as `TAB_LIMIT` (150) needs**, because a Session can not hold 2,000 before [stage 04](04_no_tab_limit.md); stage 04 repeats the measurement with five Sessions of 2,000 Tabs. |
| C8 | `an_unchanged_catalog_is_not_read_and_a_replaced_one_is`: 100 looks of an idle Instance at a catalog that does not change make no full load, read no block and write no file (the Image's test counters; the two system calls are not counted by a test). While an Instance holds its Image, the catalog is replaced by rename twice by a second `Registry`, with files of the same length: the Instance's next read shows the new content. |
| C9 | `a_catalog_of_ede_0_4_comes_back_as_it_was`: the fixture `src/recovery/catalog/fixtures/catalog_0_4_0` (with Sessions, a folder Session, pins, groups, scratches, a remote row with a cache, and the receipts of two Instances) is opened, converted to journal mode and, with no change made, written at rest on exit. The result is byte for byte the fixture, except that the two receipts are gone and the record count says so; the frozen 0.4.0 reader and start accept it. The fixture was written by 0.4.0's own code: a throwaway test in a checkout of tag `v0.4.0` that uses its `Registry` with two Instances. |
| C10 | `the_last_instance_leaves_what_ede_0_4_reads`: while an Instance runs the magic is `EDECAT03`; after a quit of one of two Instances it still is; after the quit of the last it is `EDECAT02`, and the next start shows the Tab that was added (C9 reads such a file with the frozen 0.4.0 reader). `a_quit_waits_for_the_lock`: a quit waits for a lock that is given up in time and puts the catalog to rest; without the lock for one second it leaves journal mode, and the next start and quit puts that right. After SIGKILL of the only running Instance the magic is `EDECAT03`, and the next start shows every change that was acknowledged before the kill (C13's terminal test). |
| C11 | `a_start_beside_an_older_ede_is_refused`: with a locked `lease` in an `instances/` folder that has no `format` file, or a `format` of `2`, `0`, `x` or nothing, startup stops with the message above, the catalog's bytes are unchanged, and no new folder is left in `instances/`; with `3` or `4` it starts. The same folder with its `lease` unlocked does not stop startup and is swept. `a_catalog_at_rest_beside_an_older_ede_stays_so`: after a start whose conversion failed, an older ede starts; a change fails with the message and is not pending, what the older ede saves is read, and the file stays at rest, byte for byte; once the older ede has ended, the next change writes journal mode. |
| C12 | `ede_0_4_refuses_the_catalog_of_a_running_ede`: the 0.4.0 reader refuses an `EDECAT03` file with `Unsupported session catalog`, and `upgrade_locked` of 0.4.0 refuses it with `Unsupported recovery catalog; existing data retained`; no file or folder of the profile is created, removed or changed. Checked with a frozen copy of the two 0.4.0 functions in `registry/ede_0_4.rs`, which exists in test builds only. The product no longer has a reader of its own for at-rest files alone. |
| C13 | Terminal test `two_instances_share_the_catalog_and_the_last_puts_it_to_rest` (`tests/terminal.rs`) with real ede processes on one profile: a Tab opened in one appears in the other, in both directions; the first quits and the catalog stays in journal mode; the second is killed with SIGKILL and it stays in journal mode; a third start shows both Tabs, and after its quit the catalog is at rest and `instances/` is empty. |
| Other | `a_full_disk_does_not_stop_a_start`: with every compaction refused, a start on an at-rest catalog succeeds and lists the Sessions; a change is refused with the error and the file's bytes stay; once a compaction can go through, the next change leaves the catalog in journal mode with that change. `a_start_confirms_what_it_read`: with the sync of the loaded file or of the folder failing and no compaction possible, a start fails, removes no unused object and leaves no folder in `instances/`; the next start sweeps. `a_catalog_at_rest_is_taken_back_into_use`: an at-rest file that appears while an Instance runs is in journal mode after that Instance's next look. `an_instance_that_cannot_be_checked_may_be_running`: beside an entry whose `lease` can not be examined a start succeeds and a quit leaves journal mode; without the entry the quit puts the catalog to rest. `a_panic_leaves_the_catalog_as_it_is`: after a panic under the lock the exit leaves the catalog's bytes as they are and removes the Instance's folder. `checking_what_a_change_touches_is_enough` (`records.rs`): for 60,000 random changes the check of what a change touches gives the same verdict and the same records as the full audit. `a_block_has_the_documented_bytes` and its neighbours in `journal.rs`: the bytes of a block, the CRC's check value `0xCBF43926`, and that every changed byte of a header or block is noticed. |
| Regression | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`, the ignored tmux tests as CI runs them, and the CI benchmarks. |

Mutation checks, each made in an isolated copy:

1. With the CRC comparison of a block removed, C3 fails.
2. With the cut-back of an unfinished change removed, C2 fails for the
   change after the cut (a block is appended behind garbage).
3. With the generation check of a block removed, C3's cases of a block
   appended twice and of a skipped generation fail.
4. With a complete block that fails to apply cut instead of refused, C3
   fails.
5. With the Image's descriptor closed between looks and the identity
   taken from the path alone, C8's replace-twice case fails on ext4, which
   gives the number out again at once (199 of 200 rounds in a trial). On a
   file system that does not (tmpfs), the check is recorded as not
   reproducible there.
6. With the search for a complete block behind unreadable bytes removed,
   C3's run over the earlier blocks fails: blocks are cut.
7. With a failed cut retried later from memory, C4's two-Registry case
   fails: B's block is gone.
8. With a failed sync answered by syncing again, C4's "once, then success"
   case reports committed without a new file.
9. With the `sync_data` of an appended block removed, C4's failed-sync
   case fails.
10. With the check of what a change touches removed, a change that breaks
    a rule is not refused, and a test fails.
11. With the check for an older ede removed, C11 fails.
12. With the at-rest compaction on exit removed, C9 and C10 fail.
13. With the block not written back after a cut whose sync failed, C4's
    `a_change_that_cannot_be_taken_back_stays_open` fails.
14. With the failed sync of a refresh forgotten, C4's refresh case fails.
15. With what another Instance wrote not confirmed before it is used, a
    test fails.
16. With the check of references in a change removed, a test fails.

17 to 40 belong to the fixes after the separate review and are listed in
the [Validation record](#validation-record).

## For later stages

- [Stage 04](04_no_tab_limit.md) removes the `TAB_LIMIT` invariant, which
  is now in `check_record` of `records.rs`. It repeats C7's measurement
  with five Sessions of 2,000 Tabs; `changes_cost_the_same_with_many_tabs`
  spreads its Tabs by `TAB_LIMIT` and must be changed with it.
- [Stage 07](07_server_files.md) adds record kinds. They are written only
  for Sessions on a server, as kind 4 is written only for folder Sessions
  and kinds 5 and 6 only where pins or groups exist.
- The frozen 0.4.0 code in `registry/ede_0_4.rs` is the rewrite's order,
  the reader of the file's frame and the start. It decodes a record's
  payload with the current `codec.rs` and has no copy of 0.4.0's audit. A
  stage that must show that 0.4.0 refuses a catalog for a record kind or
  for a rule (stages 04, 07 and 09) adds the 0.4.0 code for that to the
  frozen copy.
- Every change that a test publishes is compared with `rewritten`. A stage
  that changes which records a change writes, or their order, must change
  that function in the same way or say why 0.4.x need not read the result.
- A test that wants a catalog change to stay unconfirmed fails
  `JournalSync` and `DirectorySync` together. A test that counts looks at
  the catalog counts `CatalogLook`.
- A start refused beside an older ede has no folder to remove: the
  refusal comes before the Instance's folder is made
  ([stage 01's note](01_working_files.md#for-later-stages) is corrected).
  The one start that fails after `work` exists (the catalog can not be
  confirmed) calls `remove_work` and then `remove_instance`.
- Code that waits for an open change asks `Registry::pending` after a
  failed `resolve`. Not pending means that the change was not made
  ([A change that the file has lost](#a-change-that-the-file-has-lost)):
  the caller must not take it for done and may make it again. A change
  that `transact_made` reported as made needs no such code: the
  observation ends it. A test gets such a change from `ForgetfulDisk` in
  `src/test_support.rs`.
- [Stage 12](12_final_checks.md#performance) bounds the time of adding a
  Tab by an absolute number, not by its growth with the number of Tabs.

## Implementation notes and amendments

What changed against the approved draft, and why:

- **A start is not stopped by the conversion.** The draft converted an
  at-rest catalog at every start and checked the reserve for every write.
  0.4.0 starts with less than its reserve of 512 MiB free and on a full
  disk, because it wrote nothing at a start. The conversion, and putting
  the catalog to rest, now check no reserve, and a failed conversion is
  ignored ([Compaction](#compaction)).
- **Fault points.** The draft named `IoPoint::Write` and `IoPoint::Sync`.
  Those belong to the writer of scratch objects, so a test could not aim
  at the journal. `JournalWrite`, `JournalSync`, `JournalCut` and
  `CatalogLook` were added for tests, and `IoPoint::Publish` is also
  checked before an append.
- **A cut whose sync fails.** The draft answered `Uncertain` and left the
  file without the block, while the Image and the answer said that the
  change was made; another Instance would have appended a block with the
  same generation. The block is now written back, and a failure of that
  write is a change that was not made
  ([Writing](#writing), step 6).
- **What is read is synced at once**, new blocks and a full load alike,
  also for an operation that only looks. The draft synced only the
  profile folder after a full load and said that the Image does not
  advance on a failed refresh. The cut of an unfinished append has no
  sync of its own.
- **The check for an older ede** runs before the Instance's folder is
  made, so nothing has to be removed again. An entry that can not be
  examined does not stop a start, and counts as running for "last running
  Instance".
- **After the separate review.** The first build trusted its own copy
  and its place in the file after a failed sync; its next compaction
  could have thrown away the change that another Instance had put in the
  place of a block the file had lost, and reported the lost one as made.
  Now the file is read again after a failed sync
  ([Reading](#reading)), a change whose receipt is gone was not made
  ([A change that the file has lost](#a-change-that-the-file-has-lost)),
  and an idle look confirms too. The first build also let a change write
  journal mode beside an older ede that had started after a failed
  conversion; every compaction out of the at-rest form now checks for
  one ([Compaction](#compaction)). Smaller points: an exit after a panic
  does not write the catalog; putting to rest no longer depends on
  whether the name is confirmed; the writing back and the last cut of
  step 6 have fault points.
- **After the reviewer's second look.** A change that was reported as
  made while open, and then lost, went back without a word, and only
  when the next change came. A file or folder renamed on disk kept its
  new name while every Tab went back to the old path. Now the
  observation ends an open change, a lost one is told with a notice, and
  a rename is made again
  ([A change that the file has lost](#a-change-that-the-file-has-lost)).
  Smaller points: `Registry::change` with the request of a lost change
  has a test and forgets the objects that the lost change would have
  replaced.
- **Other magics.** The draft named one text. A running Instance that
  meets a file with an unknown magic reports `Unsupported session
  catalog`; only a start reports `Unsupported recovery catalog; existing
  data retained`.
- **Where the rules live.** `records.rs` (new) holds the records in
  memory and the invariants; `audit.rs` keeps the check of a whole file.
  The audit is one pass in memory. `Reader` is a test helper.
- **Memory.** About 760 bytes per Tab, not about 250: measured as
  resident memory with 10,000 and 40,000 Tabs in a debug build.
- **Outcome.** The draft said that the cost of a change no longer grows
  with the number of Tabs. The file work does not; the preparation in
  memory does a little (0.13 ms with 150 Tabs, 0.36 ms with 10,000).
- **C1, "the existing catalog tests pass unchanged"** can not hold to the
  letter. Changed: fault injectors that failed `DirectorySync` now also
  fail `JournalSync`, because otherwise the new store confirms the
  change; tests that used the magic `EDECAT03` for "a future version" use
  `EDECAT04`; tests that publish an at-rest file behind a running
  Instance take their "before" bytes after its next look, which converts
  the file; `catalog_corruption_sweep_never_panics_or_rewrites` compares
  the rows instead of the bytes for catalogs that can be read, since a
  start and quit drops the receipt of a dead Instance; one test counted
  syncs of the folder to count full looks and now counts `CatalogLook`;
  the kill test has the points "journal", "stage" and "quit". In return
  C1 is checked by every test.
- **C2 and C3** start each case from a base with the state before the
  block. **C3**'s texts and cases are named exactly; the header and the
  base are checked for refusal and an untouched file, not for a text; "no
  object is removed" is checked for one refused start, and for a start
  that can not confirm by `a_start_confirms_what_it_read`.
- **C7** can not have 2,000 Tabs in a Session before stage 04.
- **C8** counts full loads, blocks read and files written, not system
  calls.
- **C9**'s fixture was written by 0.4.0's own code.
- **C13** was extended: one process is killed, and a third start and quit
  puts the catalog to rest. Two processes that both quit normally are
  covered by C10's unit test.
- **README.** The text that allowed running 0.3.x windows beside the new
  version was removed.

### From the full review

[Stage 12](12_final_checks.md#from-the-full-review): with the profile on a network disk
and ede open on two computers, each one's changes went over those of the other. Notes
that had been reported as stored were gone, and the catalog could be damaged. A computer
remembers the length and the bytes of a file on NFS for up to a minute. ede keeps the
catalog open and goes by its length, so it took "nothing has changed" from there. 0.4.0
opened the file anew each time.

Now a lock on the catalog itself comes before whatever reads it (`look` in
[`image.rs`](../../../src/recovery/catalog/image.rs)). That makes the computer forget what
it remembers. Another open, or asking for the length once more, does not: then the length
is right and the bytes are old, and ede cut off the other one's change as unfinished. A
catalog that has lost its name is not the current one, whatever the folder says.

Tried with a real NFS 4.2 server and two clients, by `two_computers_change_one_profile`:
twelve changes in turn, some with a new file. Without the look it fails. No other network
file system was tried. Two computers can still not share the working files of one window
where the locks of one are not seen by the other, so the README asks for a profile for
each.

Also there: a foreign file between the folders of the Instances, such as the `.DS_Store`
that Finder leaves in a folder that somebody has looked at, stopped every edit and every
save in every window: `Invalid session instance identity`. ede looks there for the work of
the others before a change. What has no name of an Instance is passed over now, as it was
already where ede removes what ended Instances have left
(`a_foreign_file_between_the_instances_stops_no_work`).

## Validation record

Status: implemented on `stage/saved_tab_list` at `0.5.0-dev.2`, based on
`c8e8b8b` of `feat/ssh-and-unlimited-tabs`. Checked in a Linux container
(4 cores, ext4).

The tests that give the evidence for C1 to C13 are named in the table
under [Acceptance and checks](#acceptance-and-checks).

Before the code was written, the first tests failed on the old store for
the expected reasons: the magic, a start beside an older ede that was not
refused, and the whole file rewritten.

### Changes, measured

`changes_cost_the_same_with_many_tabs`, release build, median of 500
rounds, each an added Tab and its removal; the time is per change and
includes the sync of the disk:

| Tabs in the profile | One change | 0.4.0, measured for the plan | Another Instance follows two changes | Start |
| --- | --- | --- | --- | --- |
| 150 | 0.13 ms | 1.6 ms | 0.06 ms | |
| 2,000 | 0.17 ms | 28 ms | 0.09 ms | |
| 10,000 | 0.36 ms | 570 ms | 0.28 ms | 31 ms |

- An idle look takes 2 to 3.5 microseconds.
- The bound of 20 ms holds. A CI step runs the measurement ("Measure
  changes of the saved tab list").
- The Tabs are in Sessions of at most 150. Five Sessions of 2,000 Tabs:
  pending, in stage 04.
- Memory: about 760 bytes per Tab (10,000 and 40,000 Tabs, debug build,
  resident memory); 105 bytes per Tab in the file.

### Other checks

- The quick check of a change against the full check: 60,000 random
  changes, the same verdict and the same records
  (`checking_what_a_change_touches_is_enough`). Outside the repository,
  0.4.0's own `audit::validate` was run on the 16,663 lists of that test:
  5,209 valid and 11,454 invalid, the same verdict on all.
- The real 0.4.0 release binary and this build on one profile, in
  terminals: each refuses to start while the other runs, with the
  specified message, and the other goes on; text typed in 0.5.0 is there
  in 0.4.0 after a quit, and back.
- `two_instances_share_the_catalog_and_the_last_puts_it_to_rest` passed
  24 of 24 runs beside busy loops.

Mutation checks, each in an isolated copy, each noticed; the numbers are
those under "Acceptance and checks": 1 to 12 as planned, and four more
(13 to 16) that the build added. For 5, on ext4, 3 of 3 runs showed the
old list (`Name 1` instead of `Name 3`). 13 is noticed by
`a_change_that_cannot_be_taken_back_stays_open`.

### Separate review

Result: two faults and two missing tests had to be fixed, and both are
fixed; smaller points are fixed as well
([Implementation notes and amendments](#implementation-notes-and-amendments)).
A second look by the reviewer: the fixes hold. It left five smaller
points, and all are taken up: a rename whose change is lost, the other
changes that were reported as made, a branch of `Registry::change`
without a test, objects not forgotten there, and one more limit.

The reviewer's random experiment: 40 runs of 2,500 steps each with three
Instances on one profile, with faults at every fault point of the
catalog, kills and quits, and every answer compared with the file.
No violation. Repeated on the fixed code with open changes that the file
loses (their bytes cut off, or turned into zeros): 8 runs of 2,500 steps
with 96 such changes and about 1,200 failed operations each, no
violation. With the first build's trust in its own copy put back, it
fails at step 1,180 of the first run. At the second look: 28 more runs of
1,500 steps with 195 lost changes, no violation.

Mutations for the fixes, each in an isolated copy, each noticed (29 also
by a wait that does not end):

17. The Instance's own copy is trusted after a failed sync.
18. A failed sync is forgotten when the file is read again.
19. What was read is not synced under the same lock.
20. A load does not sync the contents.
21. A load takes the name for confirmed.
22. A start does not confirm.
23. An older ede is not looked for before the catalog gets its other
    form.
24. The file is trusted after a block could not be put back.
25. The number in `format` is not compared.
26. An entry that can not be checked counts as ended.
27. An at-rest catalog met while running stays so.
28. An idle look does not confirm.
29. A lost change stays open after `resolve`.
30. A lost change stays open after a look.
31. The memory is written after a panic.
32. A lost move is not ended.
33. A lost close is not ended.
34. A lost checkpoint is not ended.
35. An open change is not settled by the observation.
36. A lost rename is not made again.
37. It is made again whatever is at the paths.
38. A rename that can not be made again is tried for ever.
39. The next rename does not wait for the first.
40. A rename is forgotten when making it again fails.

### Limits

- An Instance that starts after another one's sync has failed gets a
  clean answer from its own `sync_data`: Linux tells an error once, and
  not to a file opened later. It may then act on a change that the disk
  does not have. 0.4.0 has the same limit with its sync of the folder.
- An Instance that has followed another one's block with a successful
  `sync_data`, when the file then loses that block without getting
  shorter, keeps it; the next block then follows unreadable bytes and
  every reader refuses the catalog as damaged.
- Only the Instance that renamed a file or folder makes a lost rename
  again, and only while it runs. Until it has, the other Instances show
  the old path.
- No test uses a disk that really fails. What the kernel does with pages
  that the disk refused is taken from its documentation and simulated
  (ext4 keeps them as clean, other file systems drop them).
- A tail of many crafted block headers makes a start slow. Only someone
  who can write the private profile can make one.

### Regression

Linux container: `cargo fmt --all -- --check`, `cargo clippy --workspace
--all-targets --locked -- -D warnings` and `cargo test --workspace
--locked` with `ulimit -Sn 256`: 1,394 unit, 212 terminal and 97 other
tests, none failed. The ignored tmux and X11 clipboard tests, 7 and 6,
passed before the review's fixes, which do not touch what they test.

macOS and memory-capped benchmarks: passed in CI on pull request 74,
commit `6ea22c7`. Each of the 20 checks passed in one of its two runs; two
macOS jobs of one run were cancelled because GitHub had no macOS machine.
Pull request 74 is merged as `bf4f328` (2026-12-24).
