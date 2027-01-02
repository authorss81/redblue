# Phase 349 — Scope and history-writer notes

## Scope expansion from F-199-01

F-199-01 was originally a directory-permission finding: rustyline's
`History::save` widened the process-wide umask to `0o177` while creating the
history file, racing with concurrent directory creation. Fixing it required
owning the history write path, so `src/repl/editor.rs` now writes the `#V2`
history format itself with a sibling temporary file and atomic rename. As part
of that writer it also handles:

- symlink resolution at the history path (renaming onto the link would replace
  it with a regular file) with a POSIX-style 40-hop limit and clean errors on
  loops or other metadata failures;
- stale temporary-file cleanup at save time;
- refusal to replace a pre-existing history file the process cannot write;
- skipping an unchanged save when the same path still holds the same entries
  and file identity.

## Temporary-file sweep

`write_history_file` sweeps `destination`'s parent directory for regular files
named `.redblue-history-<pid>-<serial>.tmp` that are older than 10 minutes and
belong to a dead pid. A bare relative history filename has parent `"."`, so the
sweep inspects the current directory for only that exact temporary-file naming
pattern; live-pid files and recent files are never touched.
