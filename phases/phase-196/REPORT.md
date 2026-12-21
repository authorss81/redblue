# Phase 196 — Implement Built-In Production Profiler & Flamegraph Exporter (`rb profile`)

## Reproduction (before → after)

Before the change, `rb profile` fell through to the CLI usage path:

```
$ target/debug/rb profile examples/hello.rb
Redblue v0.25.0 - A programming language as readable as plain English
Usage:
  rb ...
...
exit status 1
```

After the change, `rb profile examples/hello.rb` writes an ordered hotspot
table to stderr, and `rb profile --folded examples/hello.rb` writes folded
stacks to stderr so every line of that stream is `stack count` even when the
profiled program prints to stdout. `rb profile` accepts the same capability
flags as `rb run` and requires every flag ahead of the file.

## What changed

| File | Lines | What |
|---|---|---|
| src/profiler.rs | +343 (new) | New deterministic profiler: per-function call/self/inclusive tick totals, ordered hotspot table rendering, folded-stack rendering, recursion-safe frame aggregation, a `(root)` frame that cannot collide with a user `main`, one-tick accounting for cached calls, and a bounded folded-stack map |
| src/interpreter.rs | +126 −15 | VM profiler state, `start_profiler` / `take_profile_report`, per-statement tick accounting, call-frame enter/exit on every path (including failures and cached calls), builtin and higher-order list frames (`profile_builtin`, `profile_builtin_scope`) on both the owned and borrowing builtin dispatch paths, and `run_isolated_in_with_profile_profiled` |
| src/lib.rs | +336 −0 | Dispatches `rb profile [--folded|--flamegraph] [--allow-*] <file> [args...]`, parses flags only ahead of the file (the boundary `rb run` uses), builds and installs a `capability::Sandbox` for the profile run, writes the report to stderr so the program owns stdout, runs lex/parse/analyze/VM, flushes partial profile output before returning a runtime failure, refuses to fabricate a report when the profiler never started, and documents the command in `rb help` |
| tests/profile_cli_test.rs | +753 (new) | End-to-end CLI tests for hotspot ordering, determinism, folded stacks, recursion, a user function named `main`, cached calls, program arguments, the flamegraph alias, `--help`, after-file program arguments, stderr separation with a printing program, capability grants and denials, builtin rows, deep recursion at a large call depth, zero-work scripts, failing programs, and bad arguments |

## Tests added

| Test | Edge class covered |
|---|---|
| profile_prints_ordered_hotspot_table_with_self_and_inclusive_totals | singleton/boundary; ordered hotspot table, exact self/inclusive totals, deterministic repeat output, empty program stdout |
| profile_folded_flag_exports_folded_stacks | folded stack syntax and nested caller/callee paths, no table header on stderr, empty program stdout |
| edge_folded_output_parses_when_the_program_prints | malformed_input/boundary; a printing program's `say` output stays on stdout and every stderr line parses as `stack count`, starting with the first line |
| edge_recursive_calls_are_counted_and_keep_the_recursion_stack | nesting_recursion; recursive call count, repeated folded frames, folded sum equals root inclusive |
| edge_user_function_named_main_stays_a_separate_row | duplicate_missing_keys; a user `to main()` stays distinct from the synthetic `(root)` frame in the table and folded stacks |
| edge_cached_function_calls_are_counted_and_visible | boundary; a cache hit still counts as a call and is charged one work unit instead of appearing with zero self/inclusive ticks |
| profile_passes_arguments_to_the_program | malformed_input/boundary; `file -- a b` and `file a` both reach `sys.argv()`, program output stays on stdout, report on stderr |
| edge_after_file_help_is_a_program_argument_not_cli_help | malformed_input; `file --help` and `file -h` reach `sys.argv()` and still profile the file rather than printing CLI help |
| edge_profile_honors_capability_flags_and_scoped_reads | malformed_input/type boundary; `--allow-read=<dir>` lets `files.exists` run and appear as a row, while a read outside the granted scope is refused with `PermissionError` naming the flag |
| edge_builtin_work_gets_its_own_hotspot_row | singleton/boundary; `uppercase`, `join` and `length` each get a row with one call and one work unit, and appear on the caller's folded stack |
| edge_flamegraph_alias_exports_folded_stacks | boundary; the documented `--flamegraph` alias selects folded stacks on stderr and not the table |
| edge_profile_help_is_answered_without_a_file | malformed_input; `-h`/`--help` ahead of any file is answered rather than refused for lacking a file |
| edge_deep_recursion_profiles_within_a_large_call_depth | resource_limit; a deep recursion under a large `REDBLUE_MAX_CALL_DEPTH` still profiles to completion with bounded folded stacks |
| edge_zero_work_script_profiles_cleanly | empty/zero; zero-tick root row, empty folded output and empty stdout, clean exit |
| failing_program_exits_non_zero_after_flushing_partial_profile | failure assertion; non-zero exit, error on stderr, partial hotspot flushed on stderr, stdout empty |
| edge_profile_rejects_unknown_flag_and_missing_file | malformed_input; unknown flag and missing file refused |
| edge_profile_args_rejects_unknown_flag_and_missing_file | failure assertion via `Result::is_err()` in `src/lib.rs` |
| profile_args_accepts_folded_before_the_file_and_refuses_it_after | failure assertion via `expect_err`; a profile flag before the file parses, after the file is refused by name |
| edge_profile_args_parses_capability_flags_like_run | failure assertion via `expect_err`; `--allow-*` parses before the file, is refused after it, and engages the sandbox |
| edge_profile_args_keeps_help_after_the_file_for_the_program | malformed_input/boundary; `program.rb --help`/`-h` become program arguments, not CLI help |
| profile_args_accepts_the_flamegraph_alias | boundary; alias sets folded export |
| edge_profile_args_passes_program_arguments_with_and_without_separator | malformed_input; `--` forwards every remaining token, positional tokens after the file are arguments |
| edge_profile_args_help_needs_no_file_and_is_not_an_error | failure assertion inverted; `-h`/`--help` parses without a file instead of erroring |
| edge_render_profile_does_not_fabricate_a_report_when_absent | empty/zero; a missing profiler renders nothing, while a genuine zero-work report still renders its header |
| edge_profiler_aggregates_recursion_and_keeps_folded_paths | nesting_recursion; profiler unit test for aggregated recursive frames |
| edge_profiler_cached_calls_are_counted_and_charged_one_tick | boundary; profiler unit test for cache-hit call/tick accounting and folded visibility |
| edge_profiler_bounds_folded_stacks_to_a_fixed_map | resource_limit; folded map stops growing past its cap and aggregates overflow ticks without losing the total |
| edge_profiler_zero_work_has_root_only_and_no_folded_lines | empty/zero; profiler unit test for a zero-work run |

## Test matrix

| Row | Status |
|---|---|
| empty | covered — zero-work script/empty program has a `(root)` row with 0 ticks and no folded lines |
| singleton | covered — one top-level statement / one call-frame path; builtin rows and calls |
| boundary | covered — exact self/inclusive counts, cached-call accounting, folded flag/alias before and after the file, folded total equals root inclusive, stdout/stderr separation |
| out_of_bounds | N/A — profiler does not index user collections; missing/unknown CLI arguments and out-of-scope file reads are covered under malformed_input |
| type_mismatch | N/A — CLI arguments are text and the language VM performs its own type checking before profiler ticks |
| numeric_boundary | N/A — ticks are non-negative saturating-by-construction counters; no arithmetic on user numbers is added |
| unicode | N/A — new behavior only displays identifiers copied verbatim from source; no new text slicing or normalization |
| nesting_recursion | covered — recursive `fib` call count, repeated folded frames, aggregated recursive profiler frames, deep recursion under a large call depth |
| duplicate_missing_keys | covered — a user function named `main` is a distinct row from the synthetic `(root)` frame; no record keys are introduced |
| malformed_input | covered — unknown profile flag, missing file, after-file flags refused or passed to the program, capability denials, lex/parse/analyze failure return clean errors |
| resource_limit | covered — profiler only records frames/ticks during a run already bounded by VM step, loop, and call-depth limits; frames are closed on every error path and the folded map is capped |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 940 passed, 0 failed |
| cargo test --test profile_cli_test | 16 passed, 0 failed |
| cargo test --test version_surface_test | 5 passed, 0 failed |
| cargo test --test stdlib_profile_test | 19 passed, 0 failed |
| rbops/verify.sh phase-196 (preflight) | pass — preflight clean, 28 rust tests / 22 edge / 5 failure assertions |

## Invariants touched

- None. No language syntax, value variants, error variants, or existing CLI
  command behavior changed. `rb profile` is an additive command; `rb run
  --profile` continues to select the standard-library profile.

## Known gaps / follow-ups

- Profiling reports deterministic statement ticks rather than wall-clock time,
  by design for reproducible output and tests. Bytecode VM profiling is not
  included; `rb profile` uses the tree-walking interpreter that `rb run` uses.
- Builtins are profiled as leaf frames charged one work unit per call; they do
  not expose per-argument or Rust-internal sub-steps, and higher-order
  `map`/`filter`/`reduce` nest the functions they apply under the builtin row.
- A cached call is charged one work unit for the lookup so its row's `Calls`
  and tick totals agree; it is not given the cost of the body it skipped.
- The folded-stack map is capped at `profiler::MAX_FOLDED_STACKS` distinct
  stacks; ticks past the cap aggregate into `(folded overflow)` rather than
  growing memory without bound.
- The profile report is written to stderr so stdout remains the program's own
  output; redirect it explicitly (`2> stacks.folded`) when saving folded stacks.
