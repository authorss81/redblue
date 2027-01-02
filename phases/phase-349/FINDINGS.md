# Phase 349 — Scope and history-writer notes

## Why owning the history writer is in scope for F-199-01

F-199-01 is caused by rustyline's `History::save` temporarily setting the
process-wide umask to `0o177` around history file creation. The only way to
remove that race from `EditSource::save` is to stop calling rustyline's save
and own the `#V2` write path. Once the writer uses a sibling temporary file and
rename instead of rustyline's in-place write, the following behaviours are
required to keep the previous kernel/rustyline semantics rather than being
unrelated scope expansion:

- **Symlink resolution and ordered component resolution** — the previous
  `File::create`/rustyline save followed symlinks through the kernel. Renaming
  directly onto a symlink would replace the link with a regular file, so the
  destination is resolved component by component (including `..` after a
  symlink, matching kernel path resolution) before the rename target is chosen.
- **Writable probe and read-only refusal** — an atomic rename only needs write
  permission on the parent directory, so without probing the existing file a
  read-only or non-writable history file would be silently replaced where the
  previous in-place save failed with `PermissionDenied`.
- **In-place fallback for foreign-owned or hard-linked files** — replacing the
  inode would change ownership of a file left by another account (for example
  `sudo rb`) and detach extra hard links, so those files are rewritten in place
  as the previous writer did.
- **Unchanged-save check** — avoids replacing the file (and its inode) on every
  flush when the exact same entries are already on disk at the same path.
- **Per-component directory creation with owner access only on newly created
  directories** — the direct fix for the umask race: the history file is
  created without touching the process-wide umask, and a pre-existing `0o500`
  history directory is refused without being widened.
- **Stale temporary-file cleanup** — the atomic writer introduces hidden
  `.redblue-history-<pid>-<serial>.tmp` siblings; sweeping those from dead pids
  keeps a crashed save from leaving files behind without touching live or recent
  ones.

## Temporary-file sweep

`write_history_file` sweeps `destination`'s parent directory for regular files
named `.redblue-history-<pid>-<serial>.tmp` that are older than 10 minutes and
belong to a dead pid. A bare relative history filename has parent `"."`, so the
sweep inspects the current directory for only that exact temporary-file naming
pattern; live-pid files and recent files are never touched.
