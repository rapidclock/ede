# 02 — Placement model

Stage version `0.4.0-dev.2`. Base `feat/tab-grouping` with stage 01 merged.
Implementation branch `stage/tab_placement` when authorized.

## Outcome

Pinned tabs and tab groups exist as shared, persisted state of a session:
the catalog stores them, registry transactions change them atomically, every
window attached to the session adopts a change without reloading its tabs,
and they survive Quit and relaunch. The user can see it through one command:
**Menu → Tabs → Pin / Unpin Tab** pins the active tab, and every window
orders its strip and Tabs pane pinned first, then groups, then ungrouped.
Pinned and grouped tabs are still drawn as ordinary headings; the strip and
pane designs arrive in stages 04 and 05. Group transactions and the
per-window collapsed set are complete here and tested through the registry
and the coordinator's requests; they get their user interface in stages 03
and 04.

## Model

- `Placement` is `Ungrouped`, `Pinned` or `Group(id)`. Every catalog tab row
  has one. A retained Recovery scratch is always `Ungrouped`.
- A `Group` has an ID, its session, the catalog generation at which it was
  created, a name, a color index 0 to 7, and a saved collapsed flag.
- Display order within a session: pinned tabs by `order`; then groups by
  creation generation, ties by ID, each with its tabs by `order`; then
  ungrouped tabs by `order`. `order` stays unique within a session, as the
  audit already requires, so there are no ties between tabs.

Invariants of every published catalog, enforced by the audit:

1. A group's ID is nonzero and differs from every other group, session and
   tab ID. The registry checks a fresh group ID for collisions as it does a
   fresh session ID.
2. A group belongs to an existing session and has at least one tab.
3. A group's creation generation is between 1 and the catalog generation.
4. A placed tab's group exists and belongs to the tab's session.
5. A group's stored name is non-empty, trimmed, free of control characters,
   at most 96 bytes, not `Pinned` in any letter case, and unique within its
   session ignoring case, with the folding session names use.
6. A group's color index is below 8.
7. No retained Recovery scratch is pinned or grouped.

The audit works in batches of records. References and uniqueness hold across
batches: a group record and its only tab, or two groups with one name, may
be more than a batch apart.

### Group names

Trimmed; 1 to 24 terminal cells and at most 96 bytes; no control characters;
unique in the session ignoring case; not `Pinned` in any letter case. One
function validates a name for the registry and for the dialogs of later
stages, and reports which rule failed:

| Failure | Message |
| --- | --- |
| Empty after trimming | `Name the group.` |
| Over 24 cells or 96 bytes | `Use at most 24 cells.` |
| Control character | `Use printable characters.` |
| Reserved | `Pinned is reserved.` |
| Taken | `A group named NAME already exists.` (the existing group's spelling) |

The cell limit is enforced when a name is set, not by the audit, so a change
in a later release's width tables can never make a stored profile invalid.

### Colors

`pick_color(used, random)` returns an index: uniformly among the indices no
group of the session uses, or, when all eight are used, uniformly among the
indices used least often. `random` is a caller-supplied 64-bit value so tests
are deterministic; production draws it from the same source as fresh IDs.

## Catalog format

`EDECAT02` stays. Two record kinds are added and written only when needed, so
a profile without pins or groups encodes exactly as `0.3.2` writes it. Fields
use the codec's existing encodings.

**Group record**, kind 5:

| Field | Encoding |
| --- | --- |
| Kind | byte `5` |
| Layout | byte `1` |
| Group ID | 16-byte ID |
| Session ID | 16-byte ID |
| Creation generation | 64-bit word |
| Name | length-prefixed UTF-8 text |
| Color index | byte, 0 to 7 |
| Saved collapsed flag | flag byte, 0 or 1 |

**Placed tab record**, kind 6:

| Field | Encoding |
| --- | --- |
| Kind | byte `6` |
| Layout | byte `1` |
| Placement | byte `1` for pinned; byte `2` followed by the 16-byte group ID |
| Tab | every field of a kind 2 tab record after its kind byte |

An `Ungrouped` tab is written as kind 2. Readers reject an unknown layout, an
unknown placement byte, a flag byte other than 0 or 1 and trailing bytes,
like the existing kinds. A group record need not precede the tab records
that refer to it; the audit resolves references across the whole catalog.

## Transactions

All run under the registry lock as one publication, are all or nothing, and
go through the request path that session create and rename use, so an
uncertain publication is resolved by its receipt before the window is
answered. The window sees the committed result or the error text. None
changes any `membership` revision. A request names its session and addresses
each tab by `TabAuthority` together with the placement the requesting window
believes it has.

| Change | Effect |
| --- | --- |
| `Place { tabs, to: Pinned }` | Each tab must be `Ungrouped`. They become pinned, at the end of the pinned section, in their current relative order. |
| `Place { tabs, to: Group(id) }` | Each tab must be `Ungrouped` or grouped. Tabs already in `id` are left where they are; the others join at the end, in relative order. A group emptied by this is deleted. |
| `Place { tabs, to: NewGroup { name, color } }` | Validates the name, creates the group with the proposed color if no group of the session uses it and otherwise with `pick_color`, with its collapsed flag clear, then as `Group(id)`. Answers with the new group's ID. |
| `Place { tabs, to: Ungrouped }` | Each tab must be pinned or grouped. They become the first ungrouped tabs, in relative order. A group emptied by this is deleted. |
| `Dissolve { section }` | `section` is Pinned or a group ID. Every tab the catalog has in that section, whether or not the requesting window knows it yet, becomes ungrouped as above; a group is deleted. This is Unpin All and Ungroup All. |
| `RenameGroup { id, expected_name, name }` | Validates the name. A name equal to the current one changes nothing. |
| `GroupView { session, collapsed }` | Stores the saved collapsed flag of every group listed; groups that no longer exist are skipped. The last write wins. |

### Order values

`order` is unique per session over all rows, retained Recovery scratches
included. Placement transactions rewrite rows from the locked catalog,
change only `order` and placement, never touch a retained row, and give
every changed row a value above the session's current maximum over all rows:

- Joining the end of the pinned section or of a group: the joining tabs take
  the next values, in their relative order.
- Becoming first among the ungrouped tabs: the arriving tabs take the next
  values in their relative order, and then every other ungrouped ordinary
  tab takes the values after those, in its current order.

The relative order of every pair of tabs that stay in one section is kept. A
window whose cached `order` is stale gets today's `Source order changed.
Retry Move.` from an ordinary Move until its next reconcile; that is
accepted.

### Refusals

Refusals leave the catalog untouched:

| Condition | Message |
| --- | --- |
| A tab's authority or believed placement no longer matches | `Tabs changed in another window. Try again.` |
| The target group of a `Place` no longer exists | `That group no longer exists. Choose again.` |
| The group to rename, dissolve or move no longer exists | `That group no longer exists.` |
| `expected_name` is not the group's name | `Group was renamed in another window.` |
| A tab is pinned and the target is a group | `Unpin NAME before adding it to a group.` (or `Unpin N tabs …` for several) |
| A tab is grouped and the target is Pinned | `Remove NAME from its group before pinning it.` (or `Remove N tabs from their groups …`) |
| Name invalid or taken | The name messages above |

The pinned and grouped refusals are reachable only from a window whose view
is stale, or from the Actions menu; the interface does not offer the action
otherwise.

### Existing transactions

Each keeps the invariants:

- **Add** creates an ungrouped tab at the end, as today.
- **Remove** and **Reap** of a tab, and closing a session, delete a group the
  removal empties. Dead stream rows are reaped by windows through
  `reap_streams` at attach, on poll and before Add; that path deletes groups
  it empties in the same publication.
- **RestoreRetained** returns the scratch ungrouped and gives it `order`
  above the session's maximum, so it arrives last. (Today it keeps its old
  `order`.) Only the legacy migration creates retained rows; they are never
  placed.
- **Convert**, **Checkpoint**, **View**, **Focus**, **Adopt** and
  **RetargetPaths** keep placement. Save and Save As keep a tab's placement
  whatever transactions they use.
- **Move** refuses when any moved tab is pinned or grouped, with `Unpin or
  ungroup N tabs to move` (`Unpin or ungroup 1 tab to move` for one). Moved
  tabs arrive ungrouped at the end. (Moving a whole group is stage 06.)
- **Close Session with Move All** moves every scratch as today; the moved
  scratches arrive ungrouped at the end of the destination in the display
  order they had, and the closing session's groups go with it. The Close
  Session dialog says nothing extra about pins and groups.
- Where Move and Move All choose a session's focus tab because the old one
  left or the destination had none, they choose the first tab in display
  order, not the lowest `order`.

## Windows

- The coordinator keeps the session's groups and each shared tab's placement,
  taken from the catalog view on attach and on every reconcile.
- Reconcile adopts a change of `order` or placement for an existing tab in
  place: the tab keeps its document, caret, selection, undo history, claim
  and loading state, including while the window has a claim on it. It then
  puts the window's tabs in display order.
- Tabs without a row (private saved-version comparisons, and tabs whose row
  is not yet committed) are ordered with the ungrouped section: each stays
  directly after the nearest preceding shared tab that is still ungrouped
  after the change. With none, it comes after any tabs the change put first
  among the ungrouped tabs, and before the rest. They are never placed
  inside the pinned section or a group.
- The window's tab list is kept in display order, so the strip, the Tabs
  pane, Previous and Next tab and the tab shown after a close follow it
  without further change in this stage. A change of display order
  invalidates a running search across tabs, as a removal does today.
- Each tab summary sent to the terminal carries its placement, and the screen
  carries the groups (ID, name, color, tab count) in display order.
- **Collapsed sets.** The window keeps one collapsed set per session it has
  visited, for its lifetime. Saved flags seed a session's set only at the
  window's first attach to it, and for groups it first sees later. A request
  from the terminal sets a group's collapsed state. The set is written with
  `GroupView`, listing every group of the session: debounced after a change,
  when the window leaves the session, and at Quit. A window writes only
  when its set differs from what it last read or wrote, so an idle window
  never overwrites another window's choice. A refused write is retried like
  the folder panel's and never blocks Quit. A deleted group
  leaves the set. Stage 04 gives the set an effect on the screen.
- A placement request for a tab without a row is refused with `This tab
  cannot be pinned or grouped.`
- A window with no attached session (for example while it switches to
  `default` after its session was closed) refuses placement requests with
  `Pins and groups need a session.`

## Command

`toggle_pin_tab`, label **Pin / Unpin Tab**, in **Menu → Tabs** after **Tab
details**, no default key, bindable in the `global` context. On the active
tab: an ungrouped tab is pinned, a pinned tab is unpinned, and a grouped tab
reports `Remove NAME from its group before pinning it.` The status row
confirms `Pinned NAME` or `Unpinned NAME`. The active tab stays active; only
its position changes. Add the command to the README's command table and
describe pinning as far as this stage shows it.

## Acceptance and checks

| Check | Criterion |
| --- | --- |
| C1 | Group and placed-tab records round-trip with the byte layout above. A catalog without pins or groups is byte-identical to the one `0.3.2` code writes for the same state (compare against a fixture written before this stage). Unknown layout, unknown placement byte, a bad flag byte and trailing bytes are rejected. |
| C2 | The audit rejects each broken invariant 1 to 7, one test each, including a group record and its only tab more than one audit batch apart and two same-named groups in different batches. It accepts a 150-tab catalog with pinned tabs and several groups. A stored name wider than 24 cells but within 96 bytes is accepted by the audit. |
| C3 | Each `Place` target and `Dissolve` produce the specified display order, for one tab and for several non-adjacent tabs, with a retained scratch in the session. Every new `order` is unique and above the previous maximum; the retained row is untouched. Tabs already in the target group stay put. |
| C4 | A group is deleted when its last tab leaves by `Place`, `Dissolve`, Remove, Reap through `reap_streams`, and session close with and without Move All; one test per route. |
| C5 | Name validation: every rule and its message, the 24-cell and 96-byte boundaries with wide and combining characters, case-insensitive uniqueness, rename to the same name and to a different case of the same name, a stale `expected_name`. |
| C6 | `pick_color` never repeats a used color while one is free, and balances once all are used. A proposed color is honored only when free. |
| C7 | Each refusal in the table leaves the catalog byte-identical and reports its message. A stale authority and a stale believed placement are both caught. `Dissolve` includes a tab a peer added that the requester has not seen. |
| C8 | Move refuses pinned and grouped tabs and counts them; Move All drops placement and delivers scratches in display order; a session whose focus tab moved away gets its first tab in display order as focus; Convert, Checkpoint, View, Focus, Adopt and RetargetPaths keep it; Save As from a scratch and from a named file keep it; RestoreRetained returns the scratch ungrouped and last. |
| C9 | Two windows on one session: a pin, a new group, an ungroup, a dissolve and a rename made in one appear in the other after its next poll, in the same display order, with the other window's unsaved edits, caret, undo history and active tab untouched and no tab reloaded. Controlled ordering: the second window has a claim in flight during the change. A comparison tab open in the second window stays outside the group formed from its neighbours. |
| C10 | No placement transaction changes a tab's or session's `membership`: a peer's in-flight Remove with the old authority still succeeds after a pin. |
| C11 | Quit and relaunch restore pins, groups, names, colors, display order and each saved collapsed flag. Through the coordinator's request: a window's set survives a visit to another session and back; a change still inside the debounce is written when the window leaves the session; two windows writing different flags leave the last write for a third; a window that changed nothing writes nothing; `GroupView` skips a group deleted meanwhile; a refused write is retried. |
| C12 | `toggle_pin_tab` pins and unpins the active tab from the Actions menu and from a user binding, reports the grouped-tab refusal, and is refused for a private comparison tab, for a tab whose row is not yet committed, and without an attached session. |
| C13 | An uncertain publication of `Place` and of `RenameGroup` is resolved by its receipt; the window reports the committed result once. |
| C14 | PTY: start with three files, pin the third from the Actions menu, see it first in the strip, quit, relaunch, see it first again. |
| Regression | `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`. |

Mutation checks (the guards protect user data and cross-window state), each
on an isolated copy with the intended assertion failing:

- Drop the empty-group deletion in Remove: C4 and C2 fail.
- Let `Place` bump `membership`: C9 or C10 fails.
- Skip the authority comparison: C7 fails.
- Let Move accept a pinned tab: C8 fails.
- Renumber onto a retained row's `order`: the audit refuses and C3 fails.
- Remove each audit invariant in turn: its C2 test fails.

## Implementation notes and amendments

No requirement changed.

### Catalog

- **Emptied groups.** No transaction deletes a group itself. `Registry::change`
  keeps a group record only when a tab of the resulting catalog is in it, so
  every route that takes a group's last tab away, present or future, deletes
  the group in the same publication.
- **What the audit does not repeat.** Invariant 2 has two halves: the group
  has a tab, and its session exists. The audit checks the first in the
  group's own session. That tab's session reference is checked already, so
  the second follows.
- **A name nobody can see.** A name that would be drawn with no cells, such
  as a lone zero-width space, is refused with `Name the group.`
- **Close Session compares by identity.** Pinning or grouping a tab changes
  `order` values. Close Session compares the tabs it surveyed by ID, so such
  a change between the question and the answer does not refuse it.

### Windows

- **Order of work after a change.** A window that makes a change adopts the
  rows, groups and order from a snapshot taken right after it, then lets its
  next observation run in full. A publication whose acknowledgement arrives
  late returns the row as it was then; the full observation keeps that row
  from taking back a placement a peer has published since.
- **Order in Quit and Close Session.** Quit asks about modified files in tab
  order. Close Session asks about scratches in tab order, then about retained
  ones.
- **Collapsed sets.** As for the folder panel, a write is tried again every
  second while the registry is busy. For any other failure the status row
  says `Collapsed groups were not saved: ERROR`, and the set is written after
  the next change, when the window leaves the session, or at Quit.
- **Search.** A search across tabs is invalidated when tabs that were already
  there change their relative order. A tab that is merely added does not
  invalidate it.

### For later stages

- The terminal asks for changes with `Action::Placement(PlacementRequest)`:
  `TogglePin`, `Place`, `Dissolve`, `RenameGroup` and `Collapse`. `Place`
  carries each tab with the placement the user saw. The last four, `Section`,
  `PlaceTo::Group` and `PlaceTo::NewGroup` have no sender yet and carry an
  `expect(dead_code)` each, which the compiler reports as soon as the stage
  that uses them makes it wrong.
- The status row confirms with `Pinned X`, `Unpinned X`, `Added X to GROUP`,
  `Created GROUP with X`, `Removed NAME from GROUP` (one tab), `Ungrouped X`
  (several tabs), `Ungrouped GROUP` (Dissolve) and `Renamed OLD to NEW`,
  where `X` is a tab's name or `N tabs`. A request that changes nothing is
  reported in the same words: `Added 0 tabs to GROUP` when every tab is in the
  group already, `Unpinned 0 tabs` for an empty section and `Renamed Docs to
  Docs`. The dialogs should not send those.
- The screen has `groups` (`GroupSummary`: ID, name, color, tab count) and
  each `TabSummary` has its `placement`. A group none of whose tabs has
  reached the window is left out, and its tabs count as ungrouped until it
  has. The window's collapsed state is in `SessionGroups`; stage 04 has to
  add it to the summary.
- `check_name` and `pick_color` in `recovery::catalog::groups` are the ones
  to use in dialogs. The registry decides the color again under its lock.
- `display_sequence` in `editor::shared::placement` decides where tabs
  without a row go.

## Validation record

Status: implemented on `stage/tab_placement` at `0.4.0-dev.2` (`ede --version`
reports `ede 0.4.0-dev.2`). The live checks are in
[stage 08](08_integrated_live_acceptance.md#validation-record).

Tests are inline in the file they test. `placement` below is
`recovery::catalog::registry::placement`, and `windows` is
`editor::shared::placement`.

| Check | Evidence |
| --- | --- |
| C1 | `codec`: `a_catalog_without_placements_is_the_one_0_3_2_writes` (against `fixtures/catalog_0_3_2`, written by the code before this stage), `groups_and_placed_tabs_round_trip_with_their_layout`, `unknown_group_and_placement_bytes_are_refused`. |
| C2 | `audit`: `a_group_id_is_unique`, `a_group_has_a_session_and_a_tab`, `a_group_is_created_by_a_published_generation`, `a_tab_is_grouped_within_its_session`, `a_group_name_is_valid_and_unique`, `a_group_color_is_in_range`, `a_retained_scratch_is_not_placed`, each also a batch apart where it matters; `a_full_session_with_pins_and_groups_is_accepted`. |
| C3 | `placement`: `placing_tabs_gives_the_specified_display_order`. |
| C4 | `placement`: `placing_the_last_tab_elsewhere_deletes_its_group`, `dissolving_a_group_deletes_it`, `removing_the_last_tab_deletes_its_group`, `reaping_a_dead_stream_deletes_its_group`, `closing_a_session_deletes_its_groups` (with and without Move All). |
| C5 | `groups`: `names_are_checked_with_their_messages`, `names_are_limited_in_cells_and_bytes`; `placement`: `renaming_a_group_checks_the_new_and_the_expected_name`. |
| C6 | `groups`: `colors_are_drawn_from_the_least_used`; `placement`: `a_proposed_color_is_honored_only_when_free`. |
| C7 | `placement`: `refusals_name_their_reason_and_change_nothing`, `dissolving_includes_tabs_the_window_has_not_seen`. |
| C8 | `movement`: `pinned_and_grouped_tabs_do_not_move`, `focus_falls_back_to_the_first_tab_shown`; `closing`: `move_all_drops_placement_and_keeps_the_display_order`; `tabs`: `content_owner_and_view_changes_keep_the_placement`, `a_restored_scratch_arrives_last`; `windows`: `save_as_keeps_the_placement`. |
| C9 | `windows`: `another_window_follows_without_losing_anything`, `tabs_without_a_row_keep_their_neighbour`. |
| C10 | `placement`: `work_admitted_before_a_pin_still_succeeds`; C3's test compares every `membership`. |
| C11 | `windows`: `a_relaunch_restores_pins_and_groups`, `each_window_keeps_its_own_collapsed_groups`, `a_refused_save_of_collapsed_groups_is_retried`; `placement`: `saving_the_collapsed_groups_skips_deleted_ones`. |
| C12 | `app`: `the_pin_command_runs_from_the_menu_and_a_user_binding`; `windows`: `toggling_a_pin_moves_the_tab_and_reports_it`, `only_tabs_of_an_attached_session_are_placed`. |
| C13 | `placement`: `an_uncertain_change_is_resolved_by_its_receipt`; `windows`: `an_uncertain_change_is_reported_once_it_is_resolved`. |
| C14 | `tests/terminal.rs`: `a_tab_pinned_from_the_menu_stays_first_after_relaunch`. |

Two more guards have tests: `a_late_acknowledgement_keeps_a_newer_placement`
(`editor::shared::checkpoint`) and
`move_all_carries_unsaved_scratch_text_and_history` (`editor::shared::closing`),
which pins a tab between the Close Session question and the answer.

Mutation checks, each on an isolated copy. The named test fails:

| Mutation | Fails |
| --- | --- |
| Keep emptied groups | All of C4 and six others. The audit refuses the publication. |
| `Place` bumps `membership` | C10 and 13 others, C9 included |
| No authority comparison; no believed-placement comparison | C7, for each |
| Move accepts a pinned tab | C8, `pinned_and_grouped_tabs_do_not_move` |
| Renumber onto a retained row's `order` | C3 |
| Each audit invariant removed; 1 and 5 separately within a batch and across batches, 4 also without its session comparison | Its own C2 test |
| No full observation after a publication | `a_late_acknowledgement_keeps_a_newer_placement` |
| Collapsed sets always written | C11, `each_window_keeps_its_own_collapsed_groups` |
| Close Session compares rows by position, in the registry or in the window | `move_all_drops_placement_and_keeps_the_display_order` or `move_all_carries_unsaved_scratch_text_and_history` |

Linux container (Rust 1.100.0): `cargo fmt --check`, `cargo clippy
--workspace --all-targets --locked -- -D warnings` and `cargo test --workspace
--locked` with `ulimit -Sn 256` pass.

### Review

One independent review pass per `REVIEW.md` found no defect that puts data at
risk and no requirement left out. It rebuilt the C1 fixture with the `0.3.2`
encoder and got the same bytes. It found that the tests did not force a
reorder between the Close Session question and the answer, that a tab without
a row could come before a tab that a peer had added and placed between two
polls, and two inaccurate notes above. Two more passes over the fixes found
three more orders of that kind, in which a peer puts several tabs first
between two polls. All are fixed with tests, and a simulation of 1.6 million
combinations of changes found no other.

Pending for stage 08: two windows and a relaunch in macOS Terminal and Ubuntu
Ptyxis, and a running `0.3.2` window beside a profile with a pinned tab.
