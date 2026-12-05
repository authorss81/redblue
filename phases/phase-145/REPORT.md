# Phase 145 — Hermetic Statement & Branch Test Coverage Profiler (`rb test --coverage`)

## Reproduction (before the change)

`rb test --coverage` treated `--coverage` as a file to run:

```
$ cargo run --quiet --bin rb -- test --coverage
Error: IoError: Failed to read --coverage: No such file or directory (os error 2)
```

`src/testing/runner.rs` reported pass/fail counts only, and no code in
`src/testing/` or `src/interpreter.rs` recorded executed source lines or branch
arms, so there was no coverage to print.

## What changed

| File | Lines | What |
|---|---|---|
| `src/testing/coverage.rs` | new | `Coverage` collector, static statement/branch discovery over the AST, and `CoverageReport` with line/branch percentages plus uncovered line and `(line, column, arm)` branch names, so two branches on one line stay distinct |
| `src/testing/harness.rs` | +73 −10 | coverage is opt-in per harness, merged from each test block's VM, and turned into one report per file; marker-style bodies are re-lexed with their file line offset so their spans match the report |
| `src/testing/mod.rs` | +23 | exports the coverage types and adds `run_test_files_with_coverage` for the project form |
| `src/interpreter.rs` | +73 −6 | optional per-run coverage collector records executed statement lines and `if`/`unless` arms, including object `has`/method and module `export` declarations; `run_isolated_with_coverage` enables it on the VM thread |
| `src/lib.rs` | +51 −7 | parses `rb test --coverage [file]`, prints per-file coverage before the zero-test guard in both the explicit-file and project forms, and keeps the existing zero-test/failure guards |
| `tests/coverage_test.rs` | new | twenty-four tests covering empty files, full coverage, partial coverage, failing runs, default-off, the explicit-file and project-form CLI, unicode line stability, nested branches, one-line nested branches, marker-style line offsets, `unless` arms, compressed uncovered ranges, top-level exclusion, every loop form, function/object/module/try bodies, marker-style bench bodies and the zero-test CLI report |
| `src/bytecode/format.rs`, `NATIVE.md` | line references | updated the existing citation test after `src/interpreter.rs` and `src/lib.rs` grew |

## Tests added

| Test | Edge class covered |
|---|---|
| `edge_zero_statement_file_reports_full_coverage` | empty / zero statements |
| `edge_fully_covered_file_reports_one_hundred_percent` | singleton/boundary: every line and both arms reached |
| `edge_partial_coverage_lists_uncovered_lines_and_branches` | boundary/out-of-coverage: one arm and its line named |
| `edge_failing_test_run_still_reports_the_lines_it_reached` | asserts a failure is produced; coverage survives a failed run |
| `edge_malformed_source_fails_without_a_coverage_report` | malformed input: an unclosed block is a clean error and yields no report |
| `coverage_is_off_by_default` | no instrument unless asked for |
| `cli_coverage_flag_reports_a_summary` | end-to-end `rb test --coverage <file>` output, pinning the line and branch summaries independently |
| `cli_coverage_prints_the_report_before_rejecting_a_file_without_tests` | a zero-test file still prints its 100% report before the zero-test guard exits non-zero |
| `cli_project_coverage_prints_the_report_before_rejecting_a_project_without_tests` | the project form (no path) also prints the report before the zero-test guard exits non-zero |
| `cli_project_coverage_reports_when_no_files_were_measured` | the project form says `Coverage: no test files were measured` when every file fails to parse |
| `edge_unicode_source_keeps_line_numbers_stable` | unicode: multi-byte text does not shift the measured line numbers |
| `edge_nested_branches_report_each_untaken_arm` | nesting: both untaken arms of nested `if`s are named |
| `edge_marker_style_test_reports_file_line_numbers` | marker-style `// test` bodies: re-lexed spans stay on their file lines |
| `edge_unless_records_the_arm_it_took` | branch arms: `unless` records arm 0 when the body runs and arm 1 when it is skipped |
| `edge_uncovered_ranges_compress_consecutive_lines` | boundary: consecutive uncovered lines collapse into one range |
| `edge_top_level_statements_outside_tests_are_not_measured` | top-level statements the harness never executes do not depress the report |
| `edge_one_line_nested_branches_do_not_collapse_onto_the_same_arms` | branch identity: two `if`s on one line keep separate arms, so one cannot cover the other |
| `edge_two_uncovered_arms_on_one_line_render_distinctly` | display: two missed arms on one line are named by their own columns instead of collapsing into duplicate `line N arm M` entries |
| `edge_loop_bodies_are_measured_for_every_loop_form` | statement discovery: `for ... from`, `repeat ... times`, `repeat ... until` and `while` headers and bodies are all measured |
| `edge_function_body_is_measured_when_it_is_called` | lazy body: a function's declaration header and the body lines it ran on call are measured, so a called body is not dead coverage |
| `edge_object_and_method_bodies_are_measured` | declaration body: an object's `has` and method header run at declaration time, and the method body runs on call |
| `edge_module_body_and_export_are_measured` | declaration body: a module's body, function and `export` are measured at declaration time |
| `edge_try_bodies_are_measured` | statement discovery: the protected, `catch` and `finally` bodies are all walked and measured |
| `edge_marker_style_bench_body_is_measured` | marker-style `// bench` bodies are measured on their file lines, like `// test` |

## Mandatory edge-case matrix

| Row | Status |
|---|---|
| empty | covered by `edge_zero_statement_file_reports_full_coverage` |
| singleton | covered by `edge_fully_covered_file_reports_one_hundred_percent` (one loop body, both arms) |
| boundary | covered by `edge_partial_coverage_lists_uncovered_lines_and_branches` |
| out_of_bounds | N/A — coverage indexes only lines the parser produced; no user index reaches it |
| type_mismatch | N/A — the profiler reads AST spans and executed lines, not runtime values |
| numeric_boundary | N/A — percentages are derived from counts; zero counts return 100.0 rather than dividing by zero |
| unicode | covered by `edge_unicode_source_keeps_line_numbers_stable`: multi-byte source text keeps line numbers stable |
| nesting_recursion | covered by `edge_nested_branches_report_each_untaken_arm`, which descends nested `if` arms |
| duplicate_missing_keys | N/A — no maps keyed by user input |
| malformed_input | covered by `edge_malformed_source_fails_without_a_coverage_report`: the file records the existing source error and gets no report rather than a panic |
| resource_limit | N/A — the walk is linear in AST size and reuses existing parser limits |

## Gates

| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --lib` | 734 passed, 0 failed |
| `cargo test --test coverage_test` | 24 passed, 0 failed |
| `cargo test --test discovery_test --test expect_test --test record_order_test` | 105 passed, 0 failed |
| `cargo test --test else_if_test --test unless_test` | 33 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 rbops/verify.sh phase-145` | PREFLIGHT CLEAN (diff checks; no build) |

The dispatcher runs the full `cargo test --all-targets` gate after this round.


## Invariants touched

- None. `Value`, `Error`, the grammar and the `.rb` extension are unchanged.
- Coverage is opt-in: an ordinary `rb run` and a plain `rb test` create no
  collector and execute the same program as before.

## Known gaps / follow-ups

- Marker-style `// test` bodies are re-lexed with their file line offset, so
  their coverage lines and branches match the file report. The legacy marker
  scanner still ends a body at the first line trimming to `end`, so a marker
  body containing a multi-line block must not put its closing `end` alone on a
  line; real `test "..." ... end` blocks are the better form for block bodies.
- Branch coverage currently models `if` and `unless` arms. Loop bodies count as
  statements but not as a taken/not-taken branch pair.
- Function and method bodies are measured lazily: their declaration header is
  executable at declaration time and their body lines are measured when a call
  runs them, so a declared-but-never-called function reports its body as
  uncovered rather than folding it into dead top-level lines.
- Top-level statements outside a `test` or marker-style body are not measured:
  the harness never executes them, so counting them would report dead lines that
  no suite can cover.
- When a file has both a runnable marker-style body and an unrelated top-level
  syntax error, the whole-file re-parse fails, so no coverage report is recorded
  for that file even though the marker body ran; the syntax error still fails the
  suite. A real `test "..." ... end` block is unaffected because it is parsed as
  part of the file.
