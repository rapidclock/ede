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
pane designs arrive in stages 04 and 05. Group transactions are complete and
tested here, and get their user interface in stage 03.

## Model

- `Placement` is `Ungrouped`, `Pinned` or `Group(id)`. Every catalog tab row
  has one. A retained Recovery scratch is always `Ungrouped`.
- A `Group` has an ID, its session, the catalog generation at which it was
  created, a name, a color index 0 to 7, and a saved collapsed flag.
- Display order within a session: pinned tabs by `order`; then groups by
  creation generation, ties by ID, each with its tabs by `order`; then
  ungrouped tabs by `order`. Ties on `order` break by tab ID, as today.
- A window's private tabs (saved-version comparisons) have no row. They are
  always ungrouped and keep their place among the window's ungrouped tabs.

Invariants of every published catalog, enforced by the audit:

1. A group belongs to an existing session and has at least one tab.
2. A placed tab's group exists and belongs to the tab's session.
3. Group names are valid (below) and unique within a session ignoring case.
4. A group's color index is below 8.
5. No retained Recovery scratch is pinned or grouped.

### Group names

Trimmed; 1 to 24 terminal cells; no control characters; unique in the session
ignoring case, compared like session names; not `Pinned` in any letter case.
The validation lives in one function used by the registry, the audit and the
dialogs of later stages, and reports which rule failed:

| Failure | Message |
| --- | --- |
| Empty after trimming | `Name the group.` |
| Over 24 cells | `Use at most 24 cells.` |
| Control character | `Use printable characters.` |
| Reserved | `Pinned is reserved.` |
| Taken | `A group named NAME already exists.` (the existing group's spelling) |

### Colors

`pick_color(used, random)` returns an index: uniformly among the indices no
group of the session uses, or, when all eight are used, uniformly among the
indices used least often. `random` is a caller-supplied 64-bit value so tests
are deterministic; production draws it from the same source as fresh IDs.

## Catalog format

`EDECAT02` stays. Two record kinds are added and written only when needed, so
a profile without pins or groups encodes exactly as `0.3.2` writes it.

- **Group record**, kind 5: a layout byte (1), group ID, session ID, creation
  generation, name, color index, collapsed flag.
- **Placed tab record**, kind 6: a layout byte (1), the placement (pinned, or
  a group ID), then every field of a kind 2 tab record. `Ungrouped` tabs are
  written as kind 2.

Readers reject an unknown layout, an unknown placement tag and trailing
bytes, like the existing kinds. Record the final byte layout in the
implementation notes. A group record precedes the tab records that refer to
it, or the audit resolves references after reading all records; either is
acceptable if dangling references are rejected.

## Transactions

All run under the registry lock as one publication, are all or nothing, and
answer with the existing committed or uncertain status. None changes any
`membership` revision. A request names its session and addresses each tab by
`TabAuthority` together with the placement the requesting window believes it
has.

| Change | Effect |
| --- | --- |
| `Place { tabs, to: Pinned }` | Each tab must be `Ungrouped`. They become pinned, at the end of the pinned section, in their current relative order. |
| `Place { tabs, to: Group(id) }` | Each tab must be `Ungrouped` or grouped. Tabs already in `id` are left where they are; the others join at the end, in relative order. A group emptied by this is deleted. |
| `Place { tabs, to: NewGroup { name, color } }` | Validates the name, creates the group with the proposed color if no group of the session uses it and otherwise with `pick_color`, then as `Group(id)`. Answers with the new group's ID. |
| `Place { tabs, to: Ungrouped }` | Each tab must be pinned or grouped. They become the first ungrouped tabs, in relative order. A group emptied by this is deleted. |
| `RenameGroup { id, expected_name, name }` | Validates the name. A name equal to the current one changes nothing. |
| `GroupView { session, collapsed }` | Stores the saved collapsed flag for the listed groups; unknown groups are skipped. The last write wins. |

Ungroup All and Unpin All are `Place { to: Ungrouped }` with every tab of the
section.

Ordering is done with `order`. Joining the end of a section takes values
above the session's current maximum. Becoming first among the ungrouped tabs
renumbers the session's rows so that sorting by section and `order` gives the
required display order; the relative order of every other pair of tabs is
kept.

Refusals leave the catalog untouched:

| Condition | Message |
| --- | --- |
| A tab's authority or believed placement no longer matches | `Tabs changed in another window. Try again.` |
| The target group, or the group to rename, no longer exists | `That group no longer exists. Choose again.` |
| A tab is pinned and the target is a group | `Unpin NAME before adding it to a group.` (or `Unpin N tabs …` for several) |
| A tab is grouped and the target is Pinned | `Remove NAME from its group before pinning it.` (or `Remove N tabs from their groups …`) |
| Name invalid or taken | The name messages above |

The last two are reachable only from a window whose view is stale, or from
the Actions menu; the interface does not offer the action otherwise.

### Existing transactions

Each keeps the invariants:

- **Add** creates an ungrouped tab at the end, as today.
- **Remove** and **Reap** of a tab, and closing a session, delete a group the
  removal empties. A scratch that Remove retains for Recovery loses its
  placement; **RestoreRetained** brings it back ungrouped at the end.
- **Convert**, **Checkpoint**, **View**, **Focus**, **RetargetPaths** and
  remote adoption keep placement.
- **Move** refuses when any moved tab is pinned or grouped, with `Unpin or
  ungroup N tabs to move`. Moved tabs arrive ungrouped at the end. (Moving a
  whole group is stage 06.)
- **Close Session with Move All** moves every scratch as today; the moved
  scratches arrive ungrouped at the end of the destination, and the closing
  session's groups go with it.
- Startup synchronization, which reaps rows of streams whose owner has
  exited, deletes groups it empties in the same publication.

## Windows

- The coordinator keeps the session's groups and each shared tab's placement,
  taken from the catalog view on attach and on every reconcile.
- Reconcile adopts a change of `order` or placement for an existing tab in
  place: the tab keeps its document, caret, selection, undo history, claim
  and loading state. It then puts the window's tabs in display order.
- The window's tab list is kept in display order, so the strip, the Tabs
  pane, Previous and Next tab and the tab shown after a close follow it
  without further change in this stage.
- Each tab summary sent to the terminal carries its placement, and the screen
  carries the groups (ID, name, color, tab count) in display order.
- Each window keeps its own collapsed set, seeded from the saved flags when
  it attaches and when it first sees a group. This stage stores and restores
  the set and writes it back with `GroupView`, debounced and at Quit, like
  the folder panel's state; stage 04 gives it an effect.
- A placement request for a tab without a row (a private comparison, or a
  tab whose row is not yet committed) is refused with `This tab cannot be
  pinned or grouped.`
- Without a session, placement requests are refused with `Pins and groups
  need a session.`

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
| C1 | Group and placed-tab records round-trip. A catalog without pins or groups is byte-identical to the one `0.3.2` code writes for the same state (compare against a fixture written before this stage). Unknown layout, unknown placement tag and trailing bytes are rejected. |
| C2 | The audit rejects each broken invariant 1 to 5, one test each, and accepts a catalog with pinned tabs and several groups. |
| C3 | Each `Place` target produces the specified display order, for one tab and for several non-adjacent tabs, including the renumbering on Ungrouped. Tabs already in the target group stay put. |
| C4 | A group is deleted when its last tab leaves by `Place`, Remove, Reap, startup synchronization or session close; one test per route. |
| C5 | Name validation: every rule and its message, the 24-cell boundary with wide and combining characters, case-insensitive uniqueness, rename to the same name and to a different case of the same name. |
| C6 | `pick_color` never repeats a used color while one is free, and balances once all are used. A proposed color is honored only when free. |
| C7 | Each refusal in the table leaves the catalog byte-identical and reports its message. A stale authority and a stale believed placement are both caught. |
| C8 | Move refuses pinned and grouped tabs and counts them; Move All drops placement; Convert, Checkpoint, View, Focus, RetargetPaths and remote adoption keep it; a retained scratch loses it and returns ungrouped. |
| C9 | Two windows on one session: a pin, a new group, an ungroup and a rename made in one appear in the other after its next poll, in the same display order, with the other window's unsaved edits, caret, undo history and active tab untouched and no tab reloaded. Controlled ordering: the second window has a claim in flight during the change. |
| C10 | No placement transaction changes a tab's or session's `membership`: a peer's in-flight Remove with the old authority still succeeds after a pin. |
| C11 | Quit and relaunch restore pins, groups, names, colors, display order and each saved collapsed flag. Two windows writing different collapsed flags: the last write is what a third window starts with. |
| C12 | `toggle_pin_tab` pins and unpins the active tab from the Actions menu and from a user binding, reports the grouped-tab refusal, and is refused for a private comparison tab and without a session. |
| C13 | PTY: start with three files, pin the third from the Actions menu, see it first in the strip, quit, relaunch, see it first again. |
| Regression | `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`. |

Mutation checks (the guards protect user data and cross-window state): drop
the empty-group deletion in Remove and confirm C4 and C2 fail; let `Place`
bump `membership` and confirm C9 or C10 fails; skip the authority comparison
and confirm C7 fails.

## Implementation notes and amendments

None yet.

## Validation record

Pending. The stage is a design draft.
