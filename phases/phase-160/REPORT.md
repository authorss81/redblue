# Phase 160 — Tiered Standard Library Profiles (`core` vs `full`)

## What changed

| File | Lines | What |
|---|---|---|
| src/stdlib.rs | +135 | `StdlibProfile` (`Core`/`Full`), `CORE_MODULES`, `builtins_for`, `builtin_module`, `profile_module_error`, `builtin_for`; `builtins()` remains the `Full` default |
| src/interpreter.rs | +75 −13 | `profile` on `Vm`, `new_in_with_profile`, `run_isolated_in_with_profile`, profile-aware resolution and dotted-call refusal |
| src/bytecode/vm.rs | +26 −4 | `profile` on `BytecodeVm`, `new_in_with_profile`, profile-aware resolution and dotted-call refusal |
| src/lib.rs | +90 −9 | `run_file_with_profile`, `run_source_in_with_profile`, `run_source_value_in_with_profile`, `rb run --profile <core\|full>` and `--profile=<...>` parsing |
| tests/stdlib_profile_test.rs | +113 | six profile tests, three named `edge_*`, including a failure assertion |
| src/bytecode/format.rs | +14 −14 | NATIVE.md line-reference table moved with the source |
| NATIVE.md | +13 −13 | cited `src/lib.rs` / `src/interpreter.rs` / `src/stdlib.rs` / `src/bytecode/vm.rs` line numbers moved |

Default `rb` selects `full`, so every existing module is still bound and every
existing example keeps working. `core` binds `files`, `text`, `math` and `json`
plus the flat primitives. Calling an optional module under `core` is refused by
module name, and an unknown `--profile` value is refused instead of silently
selecting `full`.

## Tests added

| Test | Edge class covered |
|---|---|
| core_profile_binds_core_modules_and_omits_optional_ones | boundary (core/full module surface) |
| full_profile_is_the_default_and_keeps_every_module | backward compatibility |
| core_profile_runs_its_core_surface_cleanly | success path for the core surface; asserts each computed value, not merely that it ran |
| edge_core_profile_reports_a_disabled_optional_module_by_name | asserts a failure is produced; malformed/disabled capability |
| edge_unknown_profile_flag_is_refused_with_the_valid_names | empty, unknown and malformed profile flags |
| edge_profile_names_parse_case_insensitively | singleton/boundary spelling of the two valid names |

## Test requirement matrix

- empty — covered by `edge_unknown_profile_flag_is_refused_with_the_valid_names` (`""`).
- singleton — covered by `edge_profile_names_parse_case_insensitively` (one valid flag at a time).
- boundary — covered: `core` vs `full` module membership in the first two tests.
- out_of_bounds — N/A: no indexing or length arithmetic is introduced.
- type_mismatch — N/A: profiles select names, they do not coerce values.
- numeric_boundary — N/A: no numeric behaviour changed.
- unicode — N/A: profile flags are ASCII identifiers; no text handling changed.
- nesting_recursion — N/A: no recursion or nested value traversal introduced.
- duplicate_missing_keys — covered by the missing optional module failure test.
- malformed_input — covered by the unknown/empty `--profile` test.
- resource_limit — N/A: profiles add no allocation, loop or recursion path.

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --all-targets | 2657 passed, 0 failed |
| cargo test --lib | 817 passed, 0 failed |
| cargo test --test stdlib_profile_test | 6 passed, 0 failed |
| cargo test --test phase_088_scanner_test | 9 passed, 0 failed |
| RBOPS_PREFLIGHT=1 RBOPS_BASE_REF=ae47341 ../rbops/verify.sh phase-160 | PREFLIGHT CLEAN (diff-based) |

The `cargo test --all-targets` count is the one the gate reported for this tree;
the local runs during iteration were the targeted suites plus `cargo test --lib`.
The preflight run needs the phase baseline (`ae47341`) because this resumed tree
already commits the earlier attempt's tests; the dispatcher supplies that base.
Its only warning was report honesty reading the pipeline's stale copy of this
file, which the dispatcher refreshes before the gate runs.

## Invariants touched

- None. `Value`, error variants, `.rb` extension, grammar, `say`, `end`, and
  assignment are unchanged. `stdlib::builtins()` still returns the full table.

## Known gaps / follow-ups

- `rb test` and the REPL always use the `full` profile; only `rb run` accepts
  `--profile`. Selecting a profile for those entry points is a separate concern.
- Profiling is a runtime registration/selection feature; it does not yet prune
  compiled artifacts or the binary.
