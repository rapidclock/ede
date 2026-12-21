# 06 — Group move

Stage version `0.4.0-dev.6`. Base `feat/tab-grouping` with stages 01–05
merged. Implementation branch `stage/group_move` when authorized.

## Outcome

A whole group moves to another session in one step, from its row in the Tabs
pane. The group arrives with its tabs, their order and, where possible, its
name and color. This is the only way a grouped tab changes session. Pinned
tabs still never move, and a single grouped tab still cannot.

## Where it starts

- Tabs pane, Multi Select off, a group row highlighted: `[Move to Session]`
  (short label `Move`) appears between `[Ungroup All]` and `[Close Group]`.
- Nowhere else in this stage. With Multi Select on, checking every tab of a
  group does not offer a group move; the button rules of
  [stage 05](05_tabs_pane.md#multi-select-on) are unchanged.
- Without a session the button is absent.

The button opens today's session list in move mode. Its heading names the
group and its tab count in place of the tab count it shows for tabs. Choosing
a session (Enter, double-click or **Move Here**) and cancelling (Escape,
**Back**, outside click, returning to the pane with the group row still
highlighted) work as they do for tabs.

## The move

One registry transaction, all or nothing:

- The request names the group, every tab of it by `TabAuthority`, and the
  destination with its expected `membership`, as a move of tabs does. If the
  group's tabs in the catalog are not exactly the tabs named, it is refused
  with `Group changed in another window. Try again.` If the group is gone:
  `That group no longer exists.`
- Every check that applies to moving those tabs individually applies
  unchanged, with today's messages: room in the destination (150 tabs),
  duplicate paths, live streams, unresolved work in another window, a
  changed destination. A group that holds a stdin, follower or remote tab
  therefore cannot move while that tab is in it (`Cannot move a live
  stream`); the README says so.
- The tabs move as tabs move today (new `membership`, appended after the
  destination's last tab in their relative order) and stay in the group.
- The group record moves with them. It keeps its ID. In the destination it
  counts as created by this transaction, so it is the last group there, and
  its saved collapsed flag is cleared.
- **Name.** Kept when no group in the destination has it, ignoring case.
  Otherwise the first free candidate of `Name (2)`, `Name (3)`, … is used.
  A candidate that would exceed 24 cells or 96 bytes is built from the
  original name cut at a character boundary and trimmed so that it fits;
  the search continues with the cut name until a candidate is free.
- **Color.** Kept when no group in the destination uses it; otherwise
  `pick_color` over the destination's groups.
- Nothing else in either session changes placement.

## Afterwards

- The source window stays in the source session, as after a move of tabs.
  The group and its tabs leave its strip and pane. If the active tab moved,
  the window shows a visible tab chosen by the fallback for a moved tab
  ([stage 04](04_tab_strip.md#which-tab-is-shown)). Unsaved edits travel
  with their tabs exactly as they do in a move of tabs today.
- Windows attached to the destination see the group appear after their
  other groups, expanded, at their next reconcile.
- As after a move of tabs today, a completed move closes the session list
  and the pane and returns to the editor.
- Status row: `Moved group NAME to SESSION`, or `Moved group NAME to SESSION
  as NEWNAME` when it was renamed.
- A refusal leaves both sessions unchanged and is shown where a refused move
  of tabs is shown today.

## Acceptance and checks

| Check | Criterion |
| --- | --- |
| C1 | The button is present only on a group row with Multi Select off; absent on tab rows of a group, on the Pinned row, with Multi Select on and without a session. |
| C2 | A three-tab group moves: tabs, relative order, name and color arrive; the source no longer has the group; both catalogs pass the audit; relaunch shows the same. |
| C3 | Name collision: `Docs` arrives as `Docs (2)`, then `Docs (3)`; comparison ignores case; a 24-cell name is cut so the suffixed name fits, with wide characters intact; a cut candidate that is itself taken moves on to the next number. |
| C4 | Color collision draws a free color in the destination; with all eight used there, it follows `pick_color`. |
| C5 | Each blocker refuses the whole move and leaves both sessions byte-identical in the catalog: full destination, duplicate path, a live stream in the group, unresolved work in another window, destination changed since it was listed. |
| C6 | A peer adds a tab to, or removes one from, the group between listing and Move Here: refused with the group-changed message. A peer deletes the group: refused with its message. |
| C7 | The active tab in the moved group: the source window shows the next visible tab, or no tab when none is visible. A dirty tab keeps its unsaved text and undo history after switching to the destination session. |
| C8 | A destination window open during the move shows the group last among its groups and expanded; its own collapsed set is otherwise unchanged. |
| C9 | Pinned tabs and single grouped tabs are still refused by the ordinary move (`Unpin or ungroup N tabs to move`). |
| C10 | Cancel paths return to the pane with the group row highlighted and nothing changed; a completed move returns to the editor. |
| C11 | PTY: two sessions, a group of two files in the first; move it from the Tabs pane; switch sessions and find the chip and both tabs. |
| Regression | `cargo fmt --check`, `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --workspace --locked` with `ulimit -Sn 256`. |

Mutation check: skip the comparison of the named tabs with the group's
catalog tabs and confirm C6 fails; skip the destination capacity check and
confirm C5 fails.

## Implementation notes and amendments

None yet.

## Validation record

Pending. The stage is a design draft.
