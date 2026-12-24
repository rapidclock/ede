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
 0  4  length L of everything after this field, including the CRC
 4  8  generation: the previous generation plus one
12  4  operation count K, at least 1
16  …  K operations
 …  4  CRC-32 of the block from its length field to its last operation
```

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

Every read and write of the catalog already happens under the registry lock
(`registry.lock`), including the 250 ms observation of each Instance. That
stays, and the rules below rely on it.

**Loading** (a full read), under the lock:

1. Read the magic. `EDECAT02`: read and audit as today; this is the base and
   there are no blocks. `EDECAT03`: check the header's CRC, that `40 + B` is
   within the file, and that exactly N records fill B bytes; audit the base
   as a whole. Any other magic is refused as today (`Unsupported recovery
   catalog; existing data retained`).
2. Read blocks in order from the end of the base. A block is **valid** when
   it lies wholly inside the file, its length is between 21 and 4 MiB, its
   CRC matches, its generation is one more than the previous and its
   operations decode and apply (next section).
3. The first invalid block ends the journal. It is taken for an append that
   never finished: the holder of the lock cuts the file back to the end of
   the last valid block and syncs it. No error is reported, because that
   change was never acknowledged.
4. A base that fails its checks is damage. Startup, or the operation, stops
   with the existing texts (`Recovery catalog is damaged or truncated;
   existing data retained`, `Invalid session catalog record`, and the
   others), and the file is left as it is.

An unfinished append is at most one block: appends happen one at a time
under the lock, and the next one starts only after the tail has been checked.
So an invalid region of more than 4 MiB plus 4 bytes is not an unfinished
append. It is damage, and is refused like a damaged base with the file left
as it is. Within that bound, damage to a block cannot be told from an
unfinished append, and the blocks after it are cut with it. That is how an
append-only log usually behaves and it is accepted here; the base, which
holds almost everything, keeps its full audit.

**Refreshing** the Image, under the lock, before any use of it:

- Same file identity and same length as the Image's valid length: nothing to
  do. This is the whole cost of an idle observation: one `fstat`.
- Same identity, longer: read and apply the new blocks as in steps 2 and 3,
  then `sync_data` the file once so that nothing is acted on before it is
  durable (the role `verify`'s directory sync has today).
- Another identity, or shorter: load in full, then sync the profile folder.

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
   error. The change was not made.
5. `sync_data`. On success the change is made: apply it to the Image and
   answer `ChangeStatus::Committed`. On failure the block is visible but may
   not be durable: answer `ChangeStatus::Uncertain` and keep the request ID,
   exactly as a failed directory sync is handled today. `resolve` syncs
   again and looks for the receipt.
6. Fault injection points: `IoPoint::Write` before step 3 and
   `IoPoint::Sync` before step 5. A compaction keeps `IoPoint::Publish` and
   `IoPoint::DirectorySync`.

`transact_made` in [`profile.rs`](../../../src/recovery/profile.rs) and the
receipts work as today. Every change still goes through `Registry::change`.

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
  folder for the next sweep and the catalog in journal mode.
- An Instance that finds an at-rest catalog under the lock while it is
  running (identity changed, magic `EDECAT02`) converts it again.
- After a crash the catalog stays in journal mode. The next 0.5.0 start
  loads it, cuts a torn tail and carries on.

## Older versions

- **Marker.** Every 0.5.0 Instance creates the file
  `instances/<id>/format` containing `3` and a line feed, after its `lease`
  and before it releases the registry lock.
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
| C1 | Every kind of change (`Change` in `registry.rs`: new, close, move, views, place, dissolve, group rename, group view, retarget, Session create, rename, close, folder panel) applied through the journal gives the same records, in the same order, as 0.4.0's rewrite gives for the same sequence. The existing catalog tests pass unchanged against the new store. |
| C2 | For a sequence of at least 50 mixed changes, the file is cut at every byte position inside each newly appended block and loaded. Every cut gives exactly the state before that change, with the file cut back to the previous block's end; the complete block gives the state after. No cut gives an error or any other state. |
| C3 | In the last block, each single byte is changed in turn: the load gives the state before that change and cuts the block. An invalid block followed by more than 4 MiB plus 4 bytes is refused as damage and the file is left untouched. A changed byte in the header, or one in the base that breaks a record or an invariant, is refused with the existing texts. |
| C4 | A write that fails part way (`IoPoint::Write`, and a short write through the fault injector) leaves the file at its old length and the change unmade. A failed sync answers `Uncertain`; `resolve` then answers committed with the same generation, and a restart finds the change. |
| C5 | Two Instances (two `Registry` values on one profile, on their own threads, released together by a barrier) each make 500 changes. Both end with the same Image, all 1,000 changes are there, generations are consecutive, and each Instance observed every generation of the other in order. |
| C6 | A compaction by one Instance while another holds an older Image: the other's next observation loads the new file and sees every change. A compaction killed before its rename leaves the old catalog valid, and the stage file is swept at the next start. A compaction whose folder sync fails answers `Uncertain` and resolves as today. |
| C7 | With five Sessions of 2,000 Tabs: adding a Tab grows the file by no more than the Tab's record plus 64 bytes and the receipt's put; over 1,000 such changes no full load happens (a test counter); the median time of one change in a release build is under 20 ms on the Linux CI runner. The numbers for 150, 2,000 and 10,000 Tabs are recorded. |
| C8 | An idle Instance's observation does one `fstat` and no read (a test counter) while the catalog does not change. |
| C9 | A catalog file written by ede 0.4.0 (a fixture checked in under `fixtures/`, with Sessions, a folder Session, pins, groups, scratches, a remote row with a cache, and receipts) is opened, converted to journal mode and, with no change made, written at rest on exit. The result is byte for byte the fixture, except that receipts of Instances that are not running are gone. |
| C10 | After a clean quit of the last Instance the catalog's magic is `EDECAT02` and it passes the `EDECAT02` reader and audit. After a quit of one of two Instances it is still `EDECAT03`. After SIGKILL of the only Instance it is `EDECAT03`, and the next start shows every change that was acknowledged before the kill. |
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
