# Defect Spec: A click is dropped when background startup changes the layout

GitHub issue: [#37](https://github.com/rapidclock/ede/issues/37). Part of the
0.2.2 bug-squashing round on `bug/v0_2_2`.

## Observed behavior

On a no-file launch, open Settings and click **Clipboard** while the editor is
still preparing the document. If startup finishes between mouse-down and
mouse-up, the sidebar shows **Clipboard** focused while **Recovery** stays
selected. The Clipboard fields never appear, although the target stayed under
the pointer and kept its cells throughout the click.

Affected: 0.2.0 (`66f2158`) and 0.2.1 (`c9f0662`). The issue has a
deterministic unit reproduction and an intermittent PTY reproduction
(`clipboard_settings_validate_save_and_reload`, about 1 in 20 runs on macOS).

## Confirmed cause

1. Mouse-down records a `Capture` holding the control and the current layout
   generation, and focuses the control.
2. `LayoutSnapshot::signature` includes `welcome`
   (`app.screen.tab.is_none() && !app.screen.loading`). When startup finishes,
   `welcome` flips, `reconcile_layout` builds a new snapshot with the next
   generation, and `AppState::sync_layout` clears the capture because its
   generation is now stale.
3. Mouse-up therefore finds no capture and skips activation. The focus change
   from mouse-down remains.

Only Find (`preserve_search_press`) and Save As (`preserve_save_press`) had
rules that keep a press across a background redraw. Every other control lost
its click on any signature change.

## Expected behavior and acceptance criteria

1. A complete click on a control is kept across a layout change caused only by
   background state that does not change what the control does: the welcome
   flag (startup completion) and the session button label. The press is kept
   only when the terminal size is unchanged, the control keeps the same cells,
   and the press point still hits it. Focus and activation both land on that
   control.
2. All three orderings from the issue select **Clipboard**: startup completes
   before the click, between press and release, or after release.
3. The press is still dropped when the terminal is resized, the active tab
   changes, a modal opens or changes, or any other signature input changes.
   Release outside the control still cancels. Document content presses keep
   their existing document-generation rule and are not affected.
4. Existing Find and Save press rules and their tests are unchanged.
5. `clipboard_settings_validate_save_and_reload` passes repeatedly under load.

## Validation record

- Criteria 1–3. `runtime::tests::settings_click_survives_only_background_startup_completion`
  covers startup completing before, between and after the click, plus a
  resize, an active-tab change and a release outside the control. Before the
  fix it failed on `between` (Recovery stayed selected), matching the issue.
  It passes with `AppState::preserve_unchanged_press`.
- Criterion 3. `ui::tests::only_background_changed_accepts_only_welcome_and_session`
  pins which signature inputs count as background. A deliberate mutation that
  also treated the active tab as background failed that test. The extra
  check that the control keeps its exact cells is defensive: no background-only
  change moves a control today, so a mutation removing it is not observable.
- Criterion 4. `search_button_click_survives_only_tab_label_changes` and
  `save_click_survives_only_a_listing_refresh` pass unchanged.
- Criterion 5. The `terminal` binary ran 20 times with `--test-threads=8` and
  four CPU hogs on Linux x86_64 with no failure of
  `clipboard_settings_validate_save_and_reload`. The macOS PTY reproduction
  from the issue was not rerun (no macOS host available here).
- `cargo fmt --all -- --check`, `cargo clippy --all-targets --locked -- -D warnings`
  and `cargo test` passed.
