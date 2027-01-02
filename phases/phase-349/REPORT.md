# Phase 349 — Fix out-of-scope ledger finding F-199-01

## What changed
| File | Lines | What |
|---|---|---|
| src/repl/editor.rs | +1236 −6 | `EditSource::save` now writes the `#V2` history format itself instead of calling rustyline's `History::save` whose process-wide `umask(0o177)` window raced with directory creation. Entries go to a sibling temporary file with mode `0o600` (or the existing file's mode) and are atomically renamed into place, so a write failure never truncates the previous history. Symlinks at the history path are resolved (up to 40 hops; loops and metadata errors are reported, not silently replaced) and the rename lands on the target so the link is preserved; pre-existing read-only history files are refused with `PermissionDenied` rather than silently replaced; stale regular temporary files from dead pids are swept at save time. Missing parent directories are created component by component and only newly created directories get owner access ensured; pre-existing directories are never chmodded. `EditSource` tracks the last saved/loaded entries, path, and file identity, so an unchanged history at the same path is not rewritten while a different path, deleted/replaced file, corrupt load, or emptied history is written. Also includes 20 of the new unit tests in its `#[cfg(test)] mod tests` module. |
| tests/phase_349_history_directory_test.rs | +90 | Integration regression test that saves a first-run history while the process umask is `0o177`, asserting the new directory stays owner-traversable and the file keeps mode `0o600`. |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | +1 −1 | Marks F-199-01 `[RESOLVED by phase-349]`. |
| phases/phase-349/FINDINGS.md | +26 | Documents the writer scope expansion and temporary-file sweep boundary. |

## Tests added
All tests below are in `src/repl/editor.rs`'s `#[cfg(test)] mod tests` except
`edge_history_directory_created_under_a_restrictive_umask_is_owner_traversable`,
which lives in `tests/phase_349_history_directory_test.rs`.

| Test | Edge class covered |
|---|---|
| edge_history_directory_created_under_a_restrictive_umask_is_owner_traversable | resource limit / umask race / boundary mode |
| edge_a_pre_existing_read_only_history_directory_is_not_widened | resource limit / permission denied (asserts failure) |
| edge_a_directory_at_the_history_path_is_an_error | malformed input / wrong file type (asserts failure) |
| edge_history_entries_with_newlines_backslashes_and_unicode_round_trip | unicode / escapes / multiline |
| edge_a_second_save_keeps_earlier_entries_and_adds_the_new_one | boundary / state across saves |
| edge_an_empty_history_creates_neither_directory_nor_file | empty |
| edge_every_new_parent_directory_is_created_owner_traversable | nesting / nested missing parent directories |
| edge_an_unchanged_history_is_not_rewritten | unchanged state / file bytes and inode preserved |
| edge_saving_unchanged_entries_to_a_second_path_still_writes_it | different path / missing directory created |
| edge_a_deleted_history_file_is_recreated_even_when_entries_are_unchanged | file removed between load and flush |
| edge_a_corrupt_history_file_is_replaced_when_the_session_saves | malformed input / failed load rewritten |
| edge_an_existing_history_file_keeps_its_permissions_when_rewritten | boundary / pre-existing `0o640` mode preserved |
| edge_a_history_symlink_is_written_through_and_preserved | symlink / write-through and link preserved |
| edge_a_relative_history_symlink_creates_its_missing_target_directory | symlink / relative target / missing target parent directories |
| edge_a_read_only_history_file_is_not_silently_replaced | resource limit / permission denied (asserts failure) |
| edge_stale_history_temp_files_from_dead_processes_are_swept | resource / stale temporary file cleanup |
| edge_recent_history_temp_files_are_not_swept | resource / age guard for in-flight temp files across PID namespaces |
| edge_stale_history_temp_files_from_live_processes_are_kept | resource / live pid temp file preservation |
| edge_a_relative_history_path_keeps_its_parent_components | path normalization / repeated leading `..` components |
| edge_a_symlink_loop_at_the_history_path_is_an_error | symlink loop / clean failure and link preservation (asserts failure) |
| edge_a_long_symlink_chain_is_followed_or_refused | deep symlink chain / 20-hop follow and over-cap refusal (asserts failure) |

Edge-case matrix:
- empty — covered by `edge_an_empty_history_creates_neither_directory_nor_file` and the existing empty-history tests.
- singleton — covered by the single-entry first-run and second-save tests.
- boundary — covered by umask/file-mode boundary checks (`0o177`, `0o600`, `0o500`).
- out_of_bounds — N/A: no indexed collection/string slicing is added.
- type_mismatch — N/A: the change deals with paths and OS errors only.
- numeric_boundary — N/A: no numeric parsing/arithmetic is added.
- unicode — covered by the Unicode entry round-trip in `edge_history_entries_with_newlines_backslashes_and_unicode_round_trip`.
- nesting_recursion — covered by the multiple missing parent directories in `edge_every_new_parent_directory_is_created_owner_traversable`.
- duplicate_missing_keys — N/A: no records/maps are added.
- malformed_input — covered by a directory at the history path and a regular file blocking the parent directory (pre-existing test).
- resource_limit — covered by read-only/pre-existing directory refusal, restrictive-umask creation, and symlink loop/long-chain traversal limits.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1296 passed, 0 failed |
| cargo test --test phase_349_history_directory_test | 1 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-349 | pass |

## Invariants touched
- None. The history file remains in rustyline's compatible `#V2` format; public APIs and language behaviour are unchanged.

## Known gaps / follow-ups
- The atomic rename replaces the history file's inode, so its permission bits are preserved but ownership/group, ACLs, extended attributes and additional hard links are not. This is documented on `write_history_file`; an in-place write preserved them at the cost of truncating history on partial write failure.
- The temporary-file sweeper matches `.redblue-history-<pid>-<serial>.tmp` regular files in the destination's parent directory only; scope and the bare-relative-filename (`"."`) case are recorded in `FINDINGS.md`.
