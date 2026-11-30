# Defect Spec: Copy to the client clipboard through tmux

## Observed behavior

In ede 0.1.1 on an Ubuntu VM, a mouse selection copied inside an attached tmux session did not paste on the client machine. The reported connection used Eternal Terminal. The original VM and client settings are unavailable. Reproduce the remote route over SSH to the available Ubuntu VM using an isolated tmux server and a client with OSC 52 support. Drag across document text, invoke Copy, and paste on the client.

ede 0.1.1 and the 0.1.2 baseline both send a raw OSC 52 write on this path. tmux in its default `set-clipboard external` mode ignores OSC 52 originating in a pane while allowing tmux itself to send clipboard writes. The same application transport handles keyboard and menu Copy and Cut. See the [tmux clipboard documentation](https://github.com/tmux/tmux/wiki/Clipboard).

## Expected behavior and acceptance criteria

1. A mouse selection copied in an attached tmux pane with the default clipboard mode reaches the OSC 52-capable client. Preserve byte-for-byte selection contents, including UTF-8 and line endings, and retain the internal copy for Ctrl+V. Use the same transport for successful Cut.
2. Use only a client displaying the active pane on the pane's own tmux server. An unrelated or ambiguous client must not receive the copy. Recheck policy and target at server admission. A request already admitted can complete. Preserve tmux's `set-clipboard off` and ede's `clipboard.mode = "internal"` and `--safe-config` opt-outs. Keep tmux settings and existing paste buffers intact.
3. Preserve the raw OSC 52 route when tmux accepts pane writes, when tmux is unavailable, and outside tmux. Keep the 8 KiB remote limit, foreground and cancellation checks, and unconfirmed delivery semantics. The editor keeps its full internal copy if tmux or the terminal cannot deliver it.

The patch target is 0.1.3, based on 0.1.2 at `ca6d88c` on `main`. Use a development suffix until final version approval.

The explicit tmux handoff requires tmux 3.4 or later. Older tmux versions keep the preexisting OSC 52 path. Testing older builds against recent ncurses found that `load-buffer -w` could crash the tmux server.

## Validation record

- Criteria 1–3. `tmux_mouse_copy_reaches_attached_client` failed against the `0.1.2` baseline because the outer PTY received no OSC 52. It passed with the fix and checked exact multiline UTF-8, Cut and internal paste, the `on`, `external` and `off` modes, client targeting, and unchanged paste buffer history.
- Criterion 2. `tmux_clipboard_respects_private_editor_modes` and `tmux_clipboard_rechecks_policy_after_probe` passed. The latter changes the tmux option between the probe and send. A deliberate isolated mutation that removed the server admission predicate failed at the assertion that the attached client received no OSC 52.
- Criteria 1 and 3. Reproduced across SSH to Ubuntu 26.10 ARM64 with tmux 3.7b. iTerm2 on macOS received no pasteboard change from `0.1.1`. The patched build sent the exact selection to the Mac pasteboard, and the prior pasteboard was restored. The original Eternal Terminal environment was unavailable.
- Criterion 3. `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, and `cargo test --workspace --locked` passed on macOS 27.2.1 and Ubuntu 26.10 ARM64. The four explicit tmux tests passed with 3.4 on both platforms, 3.7b on Ubuntu, and 3.8 on macOS. They include `isolated_tmux_editing_and_suspend_smoke`. Existing tests cover the direct OSC 52 request, the 8 KiB limit, backpressure, and stale or revoked writes.
- Independent review confirmed the target and buffer-history fixes and verified the original raw OSC 52 path and a live tmux server with tmux 3.2 on macOS. The foreground check runs again before the first fallback byte. Final local checks passed after that change.
