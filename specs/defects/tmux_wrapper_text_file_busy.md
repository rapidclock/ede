# Defect Spec: tmux wrapper tests fail with "Text file busy"

Test-only change. Fixed on `enhance/multi_select` alongside the
[multiple carets improvement](../improvements/multi_select.md), at the user's
direction on 2026-12-21, because the failure blocked that branch's CI. It has
no version of its own.

## Observed behavior

The CI job "Coverage report (Linux)" on PR 58 at `629a543` failed once:

```text
thread 'tmux_clipboard_rechecks_policy_after_probe' panicked at tests/terminal.rs:7753:29:
called `Result::unwrap()` on an `Err` value: Os { code: 26, kind: ExecutableFileBusy, message: "Text file busy" }
```

The failing line runs the test's editor command, whose program is the `tmux`
wrapper script the test wrote one statement earlier. The same test passed on
the two previous revisions of that PR, and the PR changes neither the test
nor the tmux code.

## Expected behavior

The three tests that use `wrap_tmux` run their wrapper every time.

## Cause

On Linux, `exec` of a file that any process holds open for writing fails with
`ETXTBSY`. The tests run on several threads. While another thread is between
`fork` and `exec`, its child holds a copy of every descriptor the test process
has open, including the one `wrap_tmux` was writing the script through. Close
on exec releases it only when that child reaches `exec`. A spawn of the
wrapper inside that window fails.

Confirmed by `a_fresh_script_runs_once_its_writer_is_gone`: with a second
descriptor held open for writing, a plain spawn of a script fails with
`ExecutableFileBusy`, as in CI. The race between threads itself was not
reproduced locally; it was observed once in CI.

## Scope

`tests/terminal.rs` only: `tmux_clipboard_rechecks_policy_after_probe`,
`tmux_clipboard_skips_a_client_that_switches_sessions` and
`tmux_clipboard_uses_configured_timeout`. No application code is involved.
ede itself runs `tmux` long after the wrapper is written.

## Fix and acceptance criteria

1. The three tests spawn the wrapper through `status_of_fresh_script`, which
   retries the spawn while it fails with `ExecutableFileBusy`, within the
   shared test deadline. Any other error still fails the test at once, and so
   does a busy file that never frees.
2. A test reproduces the condition without tmux and shows the helper waits it
   out.
3. What the three tests assert is unchanged.

## Validation record

- `a_fresh_script_runs_once_its_writer_is_gone` (Linux only): a plain spawn
  fails with `ExecutableFileBusy` while a writer is open; the helper returns
  the script's exit status once the writer is dropped. Passes.
- `cargo test --locked --test terminal -- --ignored tmux --skip
  tmux_mouse_copy_reaches_attached_client`: 7 passed, with tmux 3.4 on Linux
  x86-64.
- Limitation: the cross-thread race was not reproduced under load, so the fix
  is verified against its cause, not against a recurrence. macOS does not
  raise this error for an open writer, and the new test does not run there.
