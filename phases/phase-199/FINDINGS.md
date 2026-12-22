# Phase 199 — Findings

## 1. REPL history directory can be born without owner access under rustyline's temporary umask

- **Status:** `[OPEN]` — out of scope for the documentation server phase; logged to
  `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` as `F-199-01`.
- **Location:** `src/repl/editor.rs:671-678` (`EditSource::save`), racing with
  `rustyline-18.0.1/src/history.rs:693-695` (`History::save`) and the libc
  `umask` at `history.rs:820`.

### Reproduction

`rustyline::history::History::save` temporarily sets the process-wide umask to
`S_IXUSR | S_IRWXG | S_IRWXO` (`0o177`) around `File::create(path)` to give the
history file mode `0600`. The umask is process-global, so another test thread
calling `EditSource::save` at the same moment can have its
`fs::create_dir_all(parent)` create the first-run history directory with mode
`0600` (no owner execute bit). The subsequent history write into the new
directory then fails with `PermissionDenied`:

```
cargo test --lib the_history_directory_is_created_by_the_session_that_writes_to_it
# panicked at src/repl/editor.rs:983: PermissionDenied (under the racing umask window)
```

### Impact

An unrelated existing REPL test can fail intermittently in the full parallel
suite. Phase 199 did not keep the attempted `src/repl/editor.rs` workaround
because the phase owns only the doc server (`src/doc_server.rs`, `src/lib.rs`,
`tests/doc_server_test.rs`) and the change also widens filesystem permissions
of newly created history directories.

### Required remediation (future REPL hardening phase)

1. Fix the process-wide umask race at its source instead of compensating after
   `create_dir_all`; do not silently `chmod` pre-existing directories.
2. Pin the edge that the attempted fix's own tests missed: a pre-existing
   read-only history directory (mode `0o500`) must cause `save` to return an
   error and must keep its mode unchanged. Newly created directories must be
   owner-traversable, and rejecting a directory at the history path must remain
   an error.
