# Folders: bugs fixed outside the feature

The `feat/folders` branch (`0.3.0`) also fixed defects that were already present
on `main` at `0.2.8`, outside the folder feature itself. Each bullet is one defect.
Defects in the folder feature, and defects the branch introduced and fixed
again, are recorded in the stage specifications instead.

## ede

- **Light palettes hid the status bar and rules.** Bright white on black drew
  almost black in some light palettes, such as Ptyxis `Ubuntu` light. The
  status row and rules now use the terminal's default colors.
- **Low-contrast accents on light themes.** Theme-repainted cyan and yellow
  (picker folders, Tabs, Switch, Replace Next, Replace All) became fixed
  256-color blue and orange, readable on light and dark backgrounds.
- **Terminal replies were typed into the document.** OSC, DCS, APC and PM
  strings that the terminal sends are now consumed and never become input.
- **The tail of an overlong escape sequence was typed.** A sequence over 128
  bytes reported `Unsupported terminal sequence` and then typed its remaining
  bytes into the document. It is now discarded whole.
- **A stalled clipboard copy ended ede.** If the terminal stopped reading
  during an OSC 52 copy, ede exited with status 1 and lost unsaved edits in
  named tabs. It now cancels the copy, keeps running, and reports `Terminal
  copy failed: terminal not keeping up`.
- **Highlighting worker exits were misreported.** A worker stopped by its
  memory limit was sometimes reported as a generic worker failure.
- **Crashed catalog stages were never removed.** `sessions-catalog-stage-*`
  files left by a crash stayed in the recovery profile. Startup now removes
  them.
- **An unusable recovery profile was not named.** Startup printed only the
  OS error, such as `Not a directory (os error 20)`. It now names the profile
  directory.
- **A truncated recovery catalog gave a cryptic error.** `failed to fill whole
  buffer` now reads `Recovery catalog is damaged or truncated; existing data
  retained`.
- **Go To asked for the wrong thing.** An empty Go To field said `Enter a path
  or line number`; it now says `Enter a line number`.
- **Backspace split characters.** In the Go To, Open URL, session name and
  Settings fields, Backspace removed one code point, such as an accent without
  its letter. A clipped field could also split a character. Backspace now
  removes a whole displayed character.
- **A zero-size terminal stopped ede with piped input.** Starting with piped
  stdin in a terminal that reported 0×0 ended ede. It now waits for a size.
- **Piped input that ended in a tiny window stayed blank.** It now appears
  once the window is large enough, without a key press.
- **Input while a tab opened was dropped silently.** The status row now shows
  `Input ignored until Ready` until the tab is ready.
- **Quitting left a temporary folder.** Quitting while following a file or
  reading stdin could leave an empty `ede-*` folder in `TMPDIR`. Exit now
  waits briefly for those readers to clean up.
- **A restored cached remote tab could skip the exit cleanup.** The tab was
  marked as streamed only after its reader had started.
- **A local copy's report was lost.** After saving a remote tab as a local
  copy, `Saved local copy as NAME` could be replaced by `Ready` before it was
  shown.
- **A refresh warning outlived its cause.** `File refresh unavailable`
  stayed in the status bar after the file came back.
- **Dialog scrolling carried over.** A dialog scrolled with Down or End made
  the next dialog open scrolled, hiding its first line, and Home scrolled
  further down.
- **Home and End overshot the Replace All confirmation.** They scrolled its
  text past the end; Home now goes to the top and End to the last line.
- **The empty-session prompt overlapped Find & Replace.** At 40×8 the Open
  File and New Scratch prompt was drawn through the search window.
- **Long Find & Replace footer messages were cut silently.** They now end
  with `…`, and Summary shows the full text.
- **A new Find kept old Replace results.** Pressing Find again for the same
  text kept the earlier `Replaced` rows above the live matches.
- **The macOS pasteboard accepted a socket.** Its staging check treated a
  socket as a regular file.
- **On macOS, `fg` ended a background ede.** `ede &` stopped correctly when it
  reached for the terminal, but `fg` then ended it with `Interrupted system
  call`. Raw-mode changes are now retried.
- **On macOS, a resize could go unseen until the next key.** The terminal
  reader could block on a readiness report with no input queued. It now reads
  only when bytes are waiting.

## Tests and CI

- **Highlighting tests timed out under load.** Requests that only timed out
  are retried.
- **One highlighting test had a 250 ms wall-clock deadline.**
  `retained_revision_highlighting_rebases_and_override_survives_eof` now uses
  the shared test budget.
- **The clipboard backpressure test rarely blocked.** Its frame often fit in
  the PTY buffer, so a broken signal path was caught only about 3 times in
  11. It now always blocks.
- **Terminal tests pressed keys before settings had loaded.** ede ignores
  keys until then, so 21 older tests could fail on a slow runner. The harness
  now holds keys until the editor accepts them.
- **Terminal tests read `>Details<` as Tab Details having closed.** Eight
  tests sent the next key too early, and two keys could then be read as one.
- **A label check read across a wrapped row.**
  `settings_diagnostic_opens_and_returns_to_settings` failed on macOS after a
  resize.
- **A stale click failed a test.** `mouse_tabs_overflow_and_stale_release`
  failed when its click landed on a layout that had just changed. It now
  repeats the click.
