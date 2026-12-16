# 01 — Folder sessions

Final stage version `0.3.0-stage1`. Base `feat/folders`. Implementation branch
`stage/folders_sessions` when authorized.

## Outcome

Open Folder in the Open picker and `ede DIR` each create a new session bound
to that folder and named after it. The binding survives Quit and relaunch.
A session whose folder is missing at startup is marked in the Sessions pane,
cannot be switched to, and can be closed. The side panel arrives in
[stage 02](02_side_panel.md); until then a folder session looks like any other
session apart from its name and the folder path shown in Sessions.

## Opening a folder

- In Open mode the picker shows an **Open Folder** button after **Open**,
  following the picker's existing button layout and focus order. Follow, Save,
  Export and SaveRemote modes do not show it.
- Open Folder targets, in order: the folder typed in the path field if the
  field names an existing directory; the highlighted row if it is a directory;
  otherwise the picker's current directory. A typed path that does not exist
  or is not a directory reports `NAME is not a folder.` in the picker's message
  row and keeps the picker open.
- The folder must be readable and listable. A failure reports the OS error in
  the picker's message row and creates nothing.
- On success the picker closes, a new folder session is created, and this
  window switches to it. Other windows are unaffected.
- `ede DIR` validates `DIR` the same way before any session is created, then
  starts in the new folder session. These are usage errors reported on stderr
  with a non-zero exit, before the terminal is taken over:
  - a directory together with file arguments,
  - more than one directory,
  - a directory with piped stdin or `--follow`.

## Root path

Store the path made absolute against the current directory with `.` and `..`
components resolved lexically, but without resolving symlinks. The user sees
the path they chose. Store native bytes; do not require UTF-8.

## Naming

- Base name: the final component of the stored root. The root directory is
  named `/`. Replace control characters with `�` and trim surrounding
  whitespace. An empty result becomes `Folder`.
- If the base name is already used by a session (ignoring case), is
  `default`, or matches the reserved `Session N` pattern, try `BASE (2)`,
  `BASE (3)` and so on, choosing the smallest free number at commit time under
  the registry lock. Two concurrent opens of the same folder must get
  different names.
- The folder session is created with a generated ordinal like other sessions,
  so numbering and the stable session ID behave as today.
- Rename keeps working with today's rules. Clearing a custom name on a folder
  session restores the folder-derived name (recomputed as above).

## Catalog

- Add a folder record kind to `EDECAT02` holding the session ID and the root
  path. Stage 02 extends the same record with panel state; reserve that
  by encoding the record with a version byte so later fields can be added
  without a new kind.
- The folder record commits atomically with the new session record. Close
  removes it in the same commit that removes the session.
- A folder record whose session does not exist is an invalid catalog, like
  other dangling references.
- `0.2.x` binaries reject an unknown record kind. Note in the README's
  Storage and architecture section that a profile with a folder session cannot be opened by
  older versions.

## Sessions pane

- Show the folder path on a second line, or after the name when there is no
  room, dimmed, ending with `…` if it does not fit.
- Check each folder session's root when the pane opens and when a row is
  activated. A root that is missing, not a directory or not listable marks the
  row with a red `!` and the reason, for example `Folder not found`.
- For a marked row, **Switch**, Enter and double-click are unavailable; the
  Switch button is shown disabled. **Rename** and **Close Session** work. Close
  runs the normal close flow, including the scratch choices.
- If the root becomes available again, the next check clears the mark.

## Startup with a missing root

- If the session that this window would attach to at startup is a folder
  session with a missing root, attach `default` instead and show
  `FOLDER is missing. Open Sessions to close it.` in the status line.
- Files and scratches in the broken session are untouched until the user
  closes it.

## Acceptance and checks

- **F1.** Open Folder from the picker for a highlighted folder, the current
  folder, and a typed path, by mouse and keyboard. Verify the new session, its
  name, the switch, and that other windows stay where they are.
- **F2.** Open the same folder twice and two folders with the same name.
  Verify `src`, `src (2)`, `src (3)`, case-insensitive collisions, reserved
  names (`default`, `Session 4`), `/` and a name with a control character.
  Race two opens of the same folder with controlled ordering and verify
  distinct names.
- **F3.** `ede DIR` opens a folder session. Each usage error exits non-zero
  with a message and creates no session.
- **F4.** Quit and relaunch with a folder session: the binding and name
  return. Remove the folder, relaunch: the row is marked, Switch is disabled,
  Close works including scratch choices. Restore the folder and verify the
  mark clears.
- **F5.** Catalog round trip of the folder record, rejection of a dangling
  record, and atomic create and close. Break the dangling-record check
  deliberately and verify the intended assertion fails.
- **Live (pending until stage 06 or earlier).** Picker button placement and
  focus at 40×8 and a normal size, in macOS Terminal and Ubuntu Ptyxis.

## Validation record

Pending. The stage is a design draft.
