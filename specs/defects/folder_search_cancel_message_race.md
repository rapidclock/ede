# Defect Spec: the folder-search cancel test misses an early Escape

Test-only change. Fixed on `enhance/multi_select` alongside the
[multiple carets improvement](../improvements/multi_select.md), at the user's
direction on 2026-12-21 to fix intermittent CI failures on that branch as
they appear. It has no version of its own.

## Observed behavior

The CI job "Format, lint, and test (ubuntu-latest)" on PR 58 at `da3c92a`
failed once in `escape_cancels_a_running_folder_search`:

```text
Escape did nothing: …
│ └ Cancelled; 0 processed; 0 changed documents; Folder s… ┘
```

Escape had cancelled the search. The test waited for the text
`Folder search cancelled; ` and timed out, because the window border had cut
the message off before that text.

## Cause

The Find window's message is `{tabs}; Folder search cancelled; {found} so
far`, where `{tabs}` describes the search of the open tabs. That part is
normally short (`No matches`), because the tabs are searched before Escape
arrives. On a slow host Escape can arrive while the tabs are still being
searched. `{tabs}` is then `Cancelled; N processed; N changed documents`,
which is long enough that the 56-column border truncates the rest. The code in
`src/editor/search.rs` that builds both messages is unchanged by the branch.

Not reproduced locally: 80 runs under eight-way parallel load passed.

## Expected behavior and acceptance criteria

1. The test accepts both forms of the message as "Escape cancelled the
   search": `…Folder search cancelled; …`, and a message that starts
   `Cancelled; N processed; …`.
2. The test still requires Search Details to state
   `Folder search cancelled after …`, which is not truncated, so a search that
   was not cancelled in the folder still fails it.
3. No application behavior changes.

## Validation record

- The test passes locally; the early-Escape form was not reproduced, so the
  new branch of the check is verified by reading the message code and the CI
  screen above, not by a run that takes it.
- Limitation: whether the truncated message is acceptable to users is not
  addressed here. The full text is in Search Details.
