# Phase 203 — Unblock sysmon Slice 3: atomic lock files, path aliasing, exit status

## What changed
| File | Lines | What |
|---|---|---|
| src/vfs.rs | +48 | Native `create_exclusive` uses `OpenOptions::create_new(true)` (the atomic `O_EXCL` open); the in-memory VFS mirrors it under the map lock. |
| src/runtime.rs | +110 | `files.create_exclusive`, `files.try_lock`, and `sys.exit` builtins; a process-global requested-exit status with an `i64::MIN` sentinel so every `i32` (including `-1`) is a valid requested status. |
| src/path.rs | +135 | `path.realpath`, `path.readlink`, `path.same_file` (device+inode on Unix, canonical paths elsewhere) and `path.lstat`, plus wasm refusals. |
| src/stdlib.rs | +31 | Registers the new `files`/`path`/`sys` members, the module-only builtin names, and the effectful list. |
| src/lib.rs | +10 | `report` turns a recorded `sys.exit` status into the process status for both `run` and `vm`; the `vm` command routes failures through `report`. |
| src/interpreter.rs | +14 | Flushes already-said output before a deliberate exit fails the run. |
| src/bytecode/vm.rs | +2 | Same flush for the bytecode engine, so `rb run` and `rb vm` agree. |
| tests/phase_203_sysmon_core_test.rs | +258 | Six integration tests covering both engines and the real binary. |
| README.md, SPEC.md, SURVEY.md | ± | Document the new surface and move the affected line citations. |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | ±6 | SYS-006/SYS-007 resolved; SYS-005 partially resolved (thread/async/select/poll remain open). |

## Reproduction (before → after)
`sysmon` guarded its lock with `files.exists(lock)` then `files.write(lock.tmp)` and `files.rename(lock.tmp, lock)`, which two processes can interleave. The snippet now runs cleanly on both engines:

```
$ cat repro.rb
set lock to "target/tmp/phase203/repro.lock"
say files.create_exclusive(lock, "owner 1")
say files.create_exclusive(lock)
say files.try_lock(lock)
set info to path.lstat(lock)
say info.kind
say path.same_file(lock, lock)
say path.realpath(lock)
sys.exit(0)

$ ./target/debug/rb run repro.rb; echo $?      # yes no no file yes /abs/path 0
$ ./target/debug/rb compile repro.rb -o repro.rbc && ./target/debug/rb vm repro.rbc; echo $?
# identical output, exit 0
```

## Tests added
| Test | Edge class covered |
|---|---|
| edge_exclusive_create_and_try_lock_are_atomic_on_both_engines | boundary: first create wins, second call answers `no` on both engines |
| edge_create_exclusive_refuses_a_bad_path_or_content | malformed input / type mismatch: empty path, number content, missing lock path |
| edge_realpath_same_file_readlink_and_lstat_resolve_aliases_on_both_engines | singleton/boundary: symlink alias vs. real target vs. equal-bytes stranger; both engines (unix) |
| edge_missing_path_metadata_is_a_clean_failure | resource limit / failure: missing path makes realpath, lstat and same_file fail cleanly |
| edge_sys_exit_sets_the_process_status_and_refuses_a_bad_code | asserts failure: bad statuses refused; exit status 7 on both CLI engines, no diagnostic |
| edge_sys_exit_negative_status_is_not_mistaken_for_no_exit | numeric boundary: `-1`, `i32::MAX` accepted silently; one-past-each-end refused |

## Test matrix
| Row | Status |
|---|---|
| empty | covered — empty lock path refused; `create_exclusive(path)` with no content writes an empty file |
| singleton | covered — a single create succeeds and the immediate second create answers `no` |
| boundary | covered — index-free here; the create/lock boundary (first vs. second) is the behaviour under test |
| out_of_bounds | N/A — no indexed collection is added; the i32 status range is covered under numeric boundary |
| type_mismatch | covered — number content to `create_exclusive` is refused; missing lock path is refused |
| numeric_boundary | covered — `-1`, `0`, `i32::MAX` accepted; `2147483648` and `-2147483649` refused with a clear message |
| unicode | N/A — the new APIs pass paths as opaque OS text; no new unicode parsing or slicing |
| nesting_recursion | N/A — the new APIs do not recurse or nest |
| duplicate_missing_keys | covered — missing lock file / missing metadata path fail cleanly |
| malformed_input | covered — empty path, missing argument, non-text content, non-whole status |
| resource_limit | covered — missing files and unwritable/absent paths return clean `Io`/`Runtime` errors, never a panic |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 835 passed, 0 failed |
| cargo test --test phase_203_sysmon_core_test | 6 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| cargo test --test stdlib_gap_survey_test | 6 passed, 0 failed |
| cargo test --test stdlib_module_docs_test | 90 passed, 0 failed |
| cargo test --test libraries_policy_test | 6 passed, 0 failed |
| rbops/verify.sh phase-203 (preflight) | pass — 0 diff-based findings; 6 rust tests / 6 edge / 20 failure assertions |

## Invariants touched
- None. `rb` remains the binary name and `.rb` the source extension; no existing keyword, operator or grammar form changed.
- New behaviour: `sys.exit(code)` sets the process status (including `0` and negative codes) on both `rb run` and `rb vm`; `files.create_exclusive`/`files.try_lock` are atomic `O_EXCL` creates; `path.*` metadata is symlink-aware.

## Known gaps / follow-ups
- Threads, async, `select`/`poll` are still absent; sysmon's cooperative single-instance model does not need them now that the lock is atomic. Tracked as the remaining `[OPEN]` part of SYS-005 in `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md`.
