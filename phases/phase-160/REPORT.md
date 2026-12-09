# Phase 160 — Tiered Standard Library Profiles (`core` vs `full`)

## What changed

| File | Lines | What |
|---|---|---|
| src/stdlib.rs | +157 | `StdlibProfile` (`Core`/`Full`), `CORE_MODULES`, `builtins_for`, `builtin_module`, `profile_module_error`, `builtin_for`; `builtins()` remains the `Full` default |
| src/interpreter.rs | +66 −10 | `profile` on `Vm`, `new_in_with_profile`, `run_isolated_in_with_profile`, profile-aware resolution and dotted-call refusal; `builtin_names` follows the profile |
| src/bytecode/vm.rs | +67 −7 | `profile` on `BytecodeVm`, `new_in_with_profile`, profile-aware resolution and dotted-call refusal; the cached builtin names are keyed by profile so a `core` session keeps a binding the program defined under a name only `full` treats as a builtin |
| src/lib.rs | +108 −4 | `run_file_with_profile`, `run_source_in_with_profile`, `run_source_value_in_with_profile`, `rb run --profile <core\|full>` and `--profile=<...>` parsing; a `--profile` written after the file is refused rather than swallowed as a program argument |
| tests/stdlib_profile_test.rs | +394 | 19 profile tests: module surface, shadowing (declared and imported modules on both engines), bytecode VM and CLI dispatch, including failure, argument-passing and misplaced-flag cases |
| src/bytecode/format.rs | +15 −15 | NATIVE.md line-reference checks moved with the source |
| NATIVE.md | +13 −13 | cited `src/lib.rs` / `src/interpreter.rs` / `src/stdlib.rs` / `src/bytecode/vm.rs` line numbers moved |
| SURVEY.md | +2 −2 | re-anchored the `module_has_member` and `regex_builtin` citations after the stdlib shift |
| README.md | +4 | documents `rb run --profile core` and `--profile=core` |

Default `rb` selects `full`, so every existing module is still bound and every
existing example keeps working. `core` binds `files`, `text`, `math` and `json`
plus the flat primitives. Calling an optional module under `core` is refused by
module name, an unknown `--profile` value is refused instead of silently
selecting `full`, and a program-defined name that only `full` reserves is not
filtered out when a `core` session hands its bindings to the other engine.

## Tests added

| Test | Edge class covered |
|---|---|
| core_profile_binds_core_modules_and_omits_optional_ones | boundary (core/full module surface) |
| full_profile_is_the_default_and_keeps_every_module | backward compatibility |
| core_profile_runs_its_core_surface_cleanly | success path for the core surface; asserts each computed value, not merely that it ran |
| edge_core_profile_reports_a_disabled_optional_module_by_name | asserts a failure is produced; malformed/disabled capability |
| edge_unknown_profile_flag_is_refused_with_the_valid_names | empty, unknown and malformed profile flags |
| edge_profile_names_parse_case_insensitively | singleton/boundary spelling of the two valid names |
| edge_core_profile_lets_a_user_function_shadow_a_disabled_module_name | a `core` program's own function may use a name only `full` binds |
| edge_core_profile_lets_a_declared_module_use_a_disabled_module_name | a `core` program's declared module may use an optional module's name |
| edge_core_profile_lets_an_imported_module_use_a_disabled_module_name | a `core` program's imported module file may use an optional module's name |
| core_profile_bytecode_vm_binds_core_and_refuses_optional_modules | bytecode VM core surface plus refusal of an optional module |
| edge_core_profile_bytecode_vm_lets_a_user_function_shadow_a_disabled_module_name | the same shadowing on the bytecode VM |
| edge_core_profile_bytecode_vm_lets_an_imported_module_use_a_disabled_module_name | the same imported-module shadowing on the bytecode VM |
| edge_cli_profile_flag_without_a_file_is_refused | CLI arity: `--profile` with no file |
| edge_cli_empty_profile_value_is_refused | CLI empty profile value |
| edge_cli_equals_profile_flag_runs_the_file | `--profile=core <file>` |
| edge_cli_profile_flag_accepts_arguments_after_the_file | `--profile core <file> <arg>` reads the file from the right position |
| edge_cli_profile_flag_passes_program_arguments | arguments after the file reach `sys.argv()` |
| edge_cli_profile_flag_after_the_file_is_refused | a `--profile` after the file is refused, not silently dropped to `full` |
| edge_cli_unknown_profile_flag_is_refused | CLI refuses an unknown profile without running the file |

`src/bytecode/vm.rs` also adds the unit test
`core_user_bindings_keep_a_name_that_full_treats_as_a_builtin`, which pins the
profile-keyed builtin cache used when session bindings cross engines.

## Test requirement matrix

- empty — covered by `edge_unknown_profile_flag_is_refused_with_the_valid_names` (`""`) and `edge_cli_empty_profile_value_is_refused`.
- singleton — covered by `edge_profile_names_parse_case_insensitively` (one valid flag at a time).
- boundary — covered: `core` vs `full` module membership in the first two tests.
- out_of_bounds — N/A: no indexing or length arithmetic is introduced.
- type_mismatch — N/A: profiles select names, they do not coerce values.
- numeric_boundary — N/A: no numeric behaviour changed.
- unicode — N/A: profile flags are ASCII identifiers; no text handling changed.
- nesting_recursion — N/A: no recursion or nested value traversal introduced.
- duplicate_missing_keys — covered by the missing optional module failure test and the disabled-module name refused by the CLI.
- malformed_input — covered by the unknown/empty `--profile` tests, including the CLI refusal.
- name_shadowing — covered by the user-function, declared-module, imported-module and bytecode-VM shadow tests, plus the session-binding transfer unit test.
- resource_limit — N/A: profiles add no allocation, loop or recursion path.

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --all-targets | dispatcher-run after this report (not rerun here) |
| cargo test --lib | 818 passed, 0 failed |
| cargo test --test stdlib_profile_test | 19 passed, 0 failed |
| cargo test --test phase_088_scanner_test | 9 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-160 | PREFLIGHT CLEAN (diff-based) |

The full `cargo test --all-targets` gate is left to the dispatcher, which runs it
immediately after this report. The targeted runs above are the ones performed
during iteration: `cargo test --lib` and the touched profile/scanner suites. The
preflight run is diff-based against the phase baseline, so it does not need the
full suite rerun here.

## Invariants touched

- None. `Value`, error variants, `.rb` extension, grammar, `say`, `end`, and
  assignment are unchanged. `stdlib::builtins()` still returns the full table.

## Known gaps / follow-ups

- `rb test` and the REPL always use the `full` profile; only `rb run` accepts
  `--profile`. Selecting a profile for those entry points is a separate concern.
- `--profile` is only recognised ahead of the file (`rb run --profile core <file>`);
  a flag written after the file is refused rather than treated as a program
  argument, because silently running under `full` would bind modules the caller
  meant to omit.
- Profiling is a runtime registration/selection feature; it does not yet prune
  compiled artifacts or the binary.
