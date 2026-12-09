# Phase 203 — Findings and follow-ups

## Resolved in this phase
- **SYS-005 (file locking / atomic create)** — `files.create_exclusive(path[, content])`
  and `files.try_lock(path)` are atomic `O_EXCL` creates on the native VFS and
  insert-under-lock on the in-memory VFS. Two `sysmon` processes can no longer
  both win the lock between an existence check and a rename.
- **SYS-006 (exit status)** — `sys.exit(code)` sets the process status on both
  `rb run` and `rb vm`; `0` and negative codes are real statuses, not errors.
- **SYS-007 (path aliasing)** — `path.realpath`, `path.readlink`,
  `path.same_file` and `path.lstat` answer on both engines and detect
  symlink/hardlink aliases between a lock and a checkpoint path.

## Still open (documented, not blocking sysmon's cooperative model)
- **SYS-005 remainder — threads / async / `select` / `poll`.** Redblue remains a
  single-threaded tree-walking interpreter. `sysmon` does not need OS threads: it
  samples synchronously and can space samples with the existing `time.sleep`.
  A real concurrency primitive is a language-design change and belongs in its own
  phase; it is tracked as the `[OPEN]` remainder of SYS-005 in
  `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md`.

## Note on the exit sentinel
`sys.exit(-1)` initially collided with the `-1` "no exit requested" sentinel and
printed a diagnostic instead of exiting. The sentinel is now `i64::MIN`, so every
`i32` status is representable; `tests/phase_203_sysmon_core_test.rs` pins `-1`
and `i32::MAX` explicitly.
