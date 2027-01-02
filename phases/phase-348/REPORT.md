# Phase 348 — Fix out-of-scope ledger finding F-063-02

## What changed
| File | Lines | What |
|---|---|---|
| src/vfs.rs | +74 −5 | `vfs::rooted` joins the root first, converts the host separator to `/` and strips a leading `./`/`.\` only when the host separator is `\`, and applies the same join to the rootless (`""`/`.`) branch so POSIX backslash filenames are preserved while Windows separators are normalized consistently. Factored as `rooted_with_separator(root, relative, separator)` with a host-independent unit test covering both `'/'` and `'\\'` branches. |
| tests/vfs_path_boundary_test.rs | +126 −1 | Three regression tests for rooted-path separator handling, memory-filesystem round-trip, and empty/`.`/empty-relative-path root consistency. |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | +2 −1 | Marked F-063-02 `[RESOLVED by phase-348]` scoped to `src/vfs.rs`, and added new `[OPEN]` row F-348-01 for the sibling `cached_module_path`/`write_cache_pointer`/doc-server/helper sites. |
| phases/phase-348/FINDINGS.md | new | Documents out-of-scope finding F-348-01 with file:line sites and a POSIX-backslash reproduction. |

## Reproduction (before fix)
`rooted(Path::new("subdir"), "a\\b.rb")` returned `"subdir/a/b.rb"` instead of
`"subdir/a\\b.rb"` on POSIX, while `rooted(Path::new("."), "a\\b.rb")` returned
`"a\\b.rb"`. Writing `"subdir/a\\b.rb"` through the in-memory VFS and reading
the rooted path failed with `NotFound: No such file or directory`.

## Tests added
| Test | Edge class covered |
|---|---|
| `edge_rooted_preserves_a_backslash_filename_on_posix` | boundary / malformed_input: POSIX backslash filename preserved in both relative part and root; Windows host separator normalized |
| `edge_rooted_and_the_memory_filesystem_agree_on_a_backslash_filename` | failure assertion: the rooted path reads the stored backslash file, while the mangled split path `subdir/a/b.rb` is refused with `NotFound` |
| `edge_rooted_keeps_empty_and_dot_roots_consistent_with_joined_roots` | empty / boundary: `""`, `.` and a real root strip leading `./` and agree on backslash preservation; empty relative path under `""` yields `""` and under `subdir` yields `subdir/` |
| `vfs::tests::edge_rooted_with_separator_pins_both_host_separator_branches` | host-independent unit test exercising both `'/'` (backslash preserved) and `'\\'` (backslash normalized, `.\` stripped) branches on the Linux gate host |

## Edge-case matrix
- empty — covered: empty root `""`, root `.`, and empty relative path under both `""` and `subdir` are pinned in `edge_rooted_keeps_empty_and_dot_roots_consistent_with_joined_roots`.
- singleton — covered: a single-component relative name joined under a root is pinned alongside multi-component module paths.
- boundary — covered: `./` prefix stripping, root `.`, and a root containing a backslash are checked.
- out_of_bounds — N/A: `rooted` performs string joining only and has no indexing or range boundary.
- type_mismatch — N/A: `rooted` takes `&Path` and `&str`, so Rust's type system rejects mismatches before the call.
- numeric_boundary — N/A: no numeric computation.
- unicode — N/A: the fix touches only `\`/`/` separator characters; existing unicode path round-trip tests remain green.
- nesting_recursion — N/A: the join is a single non-recursive operation.
- duplicate_missing_keys — covered: the failure-asserting test pins that the mangled path names no key while the real key exists once.
- malformed_input — covered: backslash-as-filename-character on POSIX and Windows separator conversion are both pinned.
- resource_limit — N/A: `rooted` allocates one joined string and has no unbounded loop or buffered resource.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1276 passed, 0 failed, 0 ignored |
| cargo test --test vfs_path_boundary_test | 12 passed, 0 failed, 0 ignored |
| cargo test --test manifest_test edge_a_root_is_joined_to_a_search_path_the_way_a_program_names_it | 1 passed, 0 failed |
| cargo test --test wasm_test edge_the_in_memory_filesystem_treats_a_backslash_as_a_filename_character | 1 passed, 0 failed |
| rbops/verify.sh phase-348 | pass |

## Invariants touched
- None: language surface, keywords, values and error types are unchanged.

## Known gaps / follow-ups
- Sibling module/cache path helpers (`src/manifest.rs:2277` `cached_module_path`, `src/package.rs:1052` `write_cache_pointer`, `src/doc_server.rs:1092`, `src/build.rs:1408`, `src/repl/mod.rs` test helpers) still use unconditional `.replace('\\', "/")`. Logged as `[OPEN]` **F-348-01** in `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` and documented with a POSIX repro in `phases/phase-348/FINDINGS.md`; F-063-02 itself is scoped to `src/vfs.rs`.
