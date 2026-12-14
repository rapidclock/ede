# Defect Spec: tmux and X11 tests never run in CI and fail without a UTF-8 locale

Part of the 0.2.2 bug-squashing round on `bug/v0_2_2`. Test and CI change.

## Observed behavior

The tmux clipboard tests in `tests/terminal.rs` and the X11 clipboard test in
`tests/desktop_clipboard.rs` are `#[ignore]`d because they need tmux 3.4+ or
Xvfb, and `.github/workflows/ci.yml` never runs them. A coverage run of 0.2.1
measured `terminal/tmux.rs` at 22% and `clipboard/x11.rs` at 0% line coverage.

Running them on Linux x86_64 (Ubuntu, tmux 3.4, Xvfb) with an unset locale:

- `x11_clipboard_round_trip_and_owner_replacement` passed.
- 4 of 7 tmux tests passed. `tmux_clipboard_opt_in_targets_only_eligible_clients`
  and `tmux_clipboard_respects_private_editor_modes` failed on every run,
  showing `abc__def` instead of `abc界def` and `x`/`q` instead of box lines.
  `tmux_mouse_copy_reaches_attached_client` failed on every run with
  `No selection`.

## Confirmed causes

1. **Locale.** tmux treats clients and panes as UTF-8 only under a UTF-8
   locale. With `LANG` unset it substitutes `_` for wide characters and ACS
   letters for line drawing. With `LANG=C.UTF-8` both failing tests pass. The
   test fixture inherited whatever locale the runner had.
2. **Alt-click through tmux (open).** In `tmux_mouse_copy_reaches_attached_client`
   the editor received the plain click and the Alt release, but never the Alt
   press, so no selection endpoint was set. A 600 ms gap between the clicks
   and an explicit `bind -n M-MouseDown1Pane select-pane -t = \; send-keys -M`
   did not change the result, so it is neither tmux double-click detection nor
   a missing binding. Not yet explained. The original defect spec
   ([tmux-clipboard.md](tmux-clipboard.md)) recorded this test passing with
   tmux 3.4 on macOS and Ubuntu ARM64, so the difference may be in the tmux
   build or host.

## Expected behavior and acceptance criteria

1. `TmuxServer::command` supplies `LC_ALL=C.UTF-8` when the inherited locale
   is not UTF-8, and leaves a UTF-8 locale untouched.
2. The Linux CI job installs tmux and Xvfb and runs the ignored tmux tests and
   the X11 test, skipping only `tmux_mouse_copy_reaches_attached_client` with
   a recorded reason until cause 2 is understood.
3. The macOS job is unchanged.

## Validation record

- Criterion 1. With the locale unset, 6 of 7 tmux tests pass after the change
  (previously 4). `tmux_mouse_copy_reaches_attached_client` still fails (cause 2).
- Criterion 2. The new CI step's two commands pass locally:
  `cargo test --locked --test desktop_clipboard -- --ignored` (1 passed) and
  `cargo test --locked --test terminal -- --ignored tmux --skip tmux_mouse_copy_reaches_attached_client`
  (6 passed). The workflow YAML parses. GitHub Actions result: pending.
- Open question for the maintainer: keep the skip, or investigate cause 2
  further in this release.
