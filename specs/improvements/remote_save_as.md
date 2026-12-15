# Improvement Spec — Remote tabs: Save As a local copy, Open Remote File, tidier controls

**Status** — Draft. Open questions below need answers before implementation.
**Release** — Target `0.2.7`, a patch from `0.2.6` on `main` (given by the
user). Development builds use `0.2.7-dev.N`.
**Branch** — `enhance/remote_save_as`, based on `main` at `7aaeda0` (0.2.6).

## Current behavior (0.2.6)

1. **Poll status shown twice.** A remote tab shows `[Refresh] [Poll: …]` on
   the rule under the tab strip from 40 columns, and a clickable `Poll: …`
   segment at the right of the status bar from 64 columns. Because the status
   segment needs more width than the top buttons, it never appears without
   them. Stdin and Follow tabs have the same pair for `Follow: …`.
2. **Blank gap between the top buttons.** The stretch from just left of
   `[Refresh]` to the right edge is cleared, so the rule stops and the buttons
   sit on blank cells: `─ [Refresh]      [Poll: On]`.
3. **Save As on a remote tab does nothing useful.** Menu › File › Save As
   (F4) on a read-only tab closes the menu and puts `Document is read-only`
   in the status message. No file browser opens, and the tab stays remote.
4. **Open URL….** The command is called **Open URL…** (menu, shortcuts list,
   command id `open_url`). Its dialog is titled ` Open URL ` with one line of
   text, `Read-only http:// or https:// URL:`, above the field.
5. **Remote tab names.** The label is the last non-empty segment of the URL
   path as entered (query and `#fragment` ignored), or the host when the path
   is `/`. It is not percent-decoded and does not follow redirects; control
   characters are escaped. The tab strip and Tabs pane mark it with `@`.
   Tabs with the same label are not told apart.

## Requested outcome

### 1. One Poll status

The status bar no longer shows the `Poll: …` segment. The top-right
`[Refresh] [Poll: …]` buttons, Tab Details, and the Streams menu keep their
controls. The space the segment reserved goes back to the status text.

### 2. Rule between the buttons

The rule under the tab strip continues between `[Refresh]` and `[Poll: …]`
and between any button and the right edge, so each button reads as its own
box on the line: `─[Refresh]──────[Poll: On]`. Buttons keep their fixed
slots; a label change (`Off` → `Waiting`) still never moves its neighbour.

### 3. Save As a local copy

Save As on a remote tab opens the file browser in Save mode, as for any
other tab. The name field starts with the tab's label (the URL file name).

- Saving writes the retained bytes exactly as downloaded to the chosen path,
  through the normal Save As path (overwrite confirmation, errors, and the
  path reservation all apply).
- On success the remote tab is **replaced in place** by an ordinary local
  file tab for that path: same position in the tab strip, editable, labelled
  with the file name, caret and scroll kept. Polling and Refresh stop, the
  `@` mark, the remote status text, and the Remote and Certificate rows in Tab
  Details go away, and the tab's remote cache entry is dropped. A saved
  session restores it as the local file.
- Cancel, or a failed save, leaves the remote tab exactly as it was.
- While nothing has been downloaded yet (`Connecting`) or a download is
  still running, Save As is refused with a status message saying to wait for
  the download.

### 4. Open Remote File

- The command is renamed **Open Remote File…** in the File menu, the
  keyboard shortcuts list, and the README. The settings key `open_url` and
  any user binding to it keep working.
- The dialog is titled ` Open Remote File ` and laid out as:

  ```text
  URI: [ https://example.com/data.json          ]
  Must be http:// or https://.
  Opens read-only.
  ```

  A validation error replaces the notes' area in red, as today.

### 5. Tab names

Unchanged, and recorded here as the answer to the user's question (see
Current behavior 5). No change proposed unless the user asks for one.

## Scope and constraints

- No change to downloading, polling, TLS, Allowed domains, or the
  remote cache format beyond dropping a replaced tab's entry.
- Save As writes bytes, not re-encoded text; a BOM and line endings are kept.
- Stdin and Follow tabs keep their current Save As behavior (unless Open
  question 1 extends the status-bar change to them).

## Open questions

1. Should the status-bar `Follow: …` segment for Stdin and Follow tabs also
   go, for the same reason as Poll? Proposed: yes, for consistency.
2. An **Incomplete download** (failed part-way): allow Save As of the partial
   text, refuse it, or allow it after a confirmation? Proposed: allow, with
   the file browser's title saying `Save partial download as`.
3. Label in the dialog: the user wrote **URI**; the rest of the app says
   URL. Proposed: `URI:` as requested.

## Acceptance criteria

1. A remote tab at 64+ columns shows no `Poll:` text in the status bar; the
   top buttons still toggle and refresh.
2. The upper rule draws `─` between `[Refresh]` and `[Poll: …]` and right of
   `[Poll: …]`; slot positions are unchanged for every Poll label.
3. Save As on a downloaded remote tab opens the file browser with the label
   as the name; saving replaces the tab with an editable local tab whose file
   bytes equal the download; polling stops; the session restores the local
   file.
4. Cancel or a failed write leaves the remote tab unchanged.
5. Save As during `Connecting` or `Downloading` shows a wait message and
   opens nothing.
6. The menu, shortcuts list, and dialog say **Open Remote File**; the dialog
   shows `URI:`, `Must be http:// or https://.` and `Opens read-only.`; a
   binding saved under `open_url` still opens it.

## Validation record

Pending. No checks run yet.
