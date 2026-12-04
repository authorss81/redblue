# Phase 143 — Implement Interactive CLI Debugger & Stepper (`rb debug`)

## Reproduction (before)

```
$ rb debug target/tmp_dbg.rb
Redblue v0.4.3 - A programming language as readable as plain English
...
Usage:
  rb run <file>  Run a Redblue file
...
$ echo $?
1
```

`rb debug <file>` was not a command: the three-argument form fell into the
generic usage arm and printed help. The debugger primitives in
`src/debugger.rs` and `src/repl/debug_repl.rs` were reachable only from the REPL.

## What changed

| File | Lines | What |
|---|---|---|
| src/debug_cli.rs | +291 | `rb debug <file>` session: hook, breakpoints, `c`/`n`/`s`, frame/stack/locals, expression evaluation, breakpoint commands |
| src/lib.rs | +66 −1 | `debug` dispatch and `--break`/`-b` argument parsing; help line |
| tests/debug_cli_test.rs | +426 | end-to-end CLI tests over the real binary |
| NATIVE.md | +2 −2 | citation line numbers shifted by the new `src/lib.rs` code |
| src/bytecode/format.rs | +7 −7 | citation check line numbers moved with the source |

## Tests added

| Test | Edge class covered |
|---|---|
| debug_stops_at_a_breakpoint_and_continues | singleton / boundary |
| debug_short_break_flag_stops_the_program | `-b <line>` alias |
| debug_equals_break_spelling_stops_the_program | `--break=<line>` spelling |
| edge_debug_duplicate_breakpoint_spellings_keep_the_breakpoint | duplicate pre-run breakpoints stay armed |
| debug_next_steps_one_line_at_a_time | boundary (first line, then every line) |
| debug_evaluates_an_expression_at_a_pause_point | singleton binding evaluation |
| edge_debug_break_and_delete_round_trip | interactive `b`/`d` round-trip |
| edge_debug_quit_resumes_to_the_end | `q` resumes to the end |
| edge_debug_print_evaluation_has_a_step_limit | resource_limit / failure |
| edge_debug_with_zero_breakpoints_runs_to_completion | zero / empty |
| edge_debug_inspects_a_nested_call_stack | nesting_recursion |
| edge_debug_step_into_enters_a_nested_call | nesting_recursion |
| edge_debug_matches_run_at_the_call_depth_limit | nesting_recursion / resource_limit — `rb debug` reaches the call-depth limit on the same sized thread as `rb run` and fails with the same clean error and exit code |
| edge_debug_eof_at_a_stop_reports_and_continues | malformed_input — a stop that loses its input reports it before resuming |
| edge_debug_rejects_an_invalid_breakpoint_cleanly | malformed_input / failure |
| edge_debug_rejects_a_breakpoint_past_the_end | out_of_bounds / failure |
| edge_debug_rejects_an_unknown_flag | malformed_input / failure |
| edge_debug_reports_an_unknown_command_without_panicking | malformed_input |
| edge_debug_reports_a_runtime_failure_inside_the_session | out_of_bounds / failure |
| edge_debug_evaluates_a_type_mismatch_as_an_error | type_mismatch / failure |
| edge_debug_empty_program_runs_cleanly | empty |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 734 passed, 0 failed |
| cargo test --test debug_cli_test | 21 passed, 0 failed |
| cargo test --test debugger_test | 16 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-143 | PREFLIGHT CLEAN (exit 0) |

The full `cargo test --all-targets` was not run locally, per the phase
instructions: the dispatcher runs the full `verify.sh` gate immediately after
this run.

## Test-requirement matrix

| Row | Covered / N/A + why |
|---|---|
| empty | covered — `edge_debug_empty_program_runs_cleanly` |
| singleton | covered — a program with one binding, evaluated at a stop |
| boundary | covered — breakpoint on the first line, and stepping to the last line |
| out_of_bounds | covered — breakpoint past EOF and list index `5` on a one-item list |
| type_mismatch | covered — `p x[0]` where `x` is a number is a reported error |
| numeric_boundary | N/A — no arithmetic or numeric handling is added; evaluation uses the VM unchanged |
| unicode | N/A — no new text handling; source and values are printed verbatim by the existing formatter |
| nesting_recursion | covered — nested `outer`/`inner` stack inspection, step-into, and a recursion that reaches the call-depth limit with the same clean failure as `rb run` |
| duplicate_missing_keys | N/A — no record key handling is added |
| malformed_input | covered — invalid line, past-the-end line, unknown flag, unknown command, and EOF while stopped |
| resource_limit | covered — `edge_debug_print_evaluation_has_a_step_limit` makes `p` evaluate an unbounded loop and observes the `EVAL_MAX_STEPS` step-budget failure without hanging the session; the program itself still finishes |

## Invariants touched

- None. `rb debug` uses the existing `DebugSession` hook and does not change what
  the VM executes or the language surface.

## Known gaps / follow-ups

- Breakpoints are set before the run with `--break`/`-b`/`--break=<line>`, or
  interactively while stopped with `b`; there is no pre-run prompt. A later
  phase could add one. Pre-run breakpoints are set (not toggled), so naming the
  same line twice leaves it armed.
- `quit` resumes the program rather than aborting it, matching the REPL's
  existing `q`/`detach` answer.
