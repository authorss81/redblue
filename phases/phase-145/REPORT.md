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
| `src/testing/coverage.rs` | new | `Coverage` collector, static statement/branch discovery over the AST, and `CoverageReport` with line/branch percentages plus uncovered line and arm ranges |
| `src/testing/harness.rs` | +55 −8 | coverage is opt-in per harness, merged from each test block's VM, and turned into one report per file |
| `src/testing/mod.rs` | +23 | exports the coverage types and adds `run_test_files_with_coverage` for the project form |
| `src/interpreter.rs` | +69 −6 | optional per-run coverage collector records executed statement lines and `if`/`unless` arms; `run_isolated_with_coverage` enables it on the VM thread |
| `src/lib.rs` | +51 −7 | parses `rb test --coverage [file]`, prints per-file coverage, and keeps the existing zero-test/failure guards |
| `tests/coverage_test.rs` | new | six tests covering empty files, full coverage, partial coverage, failing runs, default-off, and the CLI |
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
| `cli_coverage_flag_reports_a_summary` | end-to-end `rb test --coverage <file>` output |

## Mandatory edge-case matrix

| Row | Status |
|---|---|
| empty | covered by `edge_zero_statement_file_reports_full_coverage` |
| singleton | covered by `edge_fully_covered_file_reports_one_hundred_percent` (one loop body, both arms) |
| boundary | covered by `edge_partial_coverage_lists_uncovered_lines_and_branches` |
| out_of_bounds | N/A — coverage indexes only lines the parser produced; no user index reaches it |
| type_mismatch | N/A — the profiler reads AST spans and executed lines, not runtime values |
| numeric_boundary | N/A — percentages are derived from counts; zero counts return 100.0 rather than dividing by zero |
| unicode | N/A — lines are counted by the lexer's 1-based line number; text content is not inspected |
| nesting_recursion | covered by the AST walk, which descends through nested test/function/loop bodies |
| duplicate_missing_keys | N/A — no maps keyed by user input |
| malformed_input | covered by `edge_malformed_source_fails_without_a_coverage_report`: the file records the existing source error and gets no report rather than a panic |
| resource_limit | N/A — the walk is linear in AST size and reuses existing parser limits |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --check | pass |
| cargo clippy -- -D warnings | pass |
| cargo test --lib | 734 passed, 0 failed |
| cargo test --test coverage_test | 7 passed, 0 failed |
| cargo test --test expect_test --test discovery_test | 59 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 rbops/verify.sh phase-145` | PREFLIGHT CLEAN (diff checks; no build) |

## Invariants touched

- None. `Value`, `Error`, the grammar and the `.rb` extension are unchanged.
- Coverage is opt-in: an ordinary `rb run` and a plain `rb test` create no
  collector and execute the same program as before.

## Known gaps / follow-ups

- Marker-style `// test` bodies are re-lexed from line 1, so their runtime line
  numbers are not file line numbers; only real `test "..." ... end` blocks are
  measured accurately. Recorded as a follow-up rather than changing the legacy
  marker scanner in this phase.
- Branch coverage currently models `if` and `unless` arms. Loop bodies count as
  statements but not as a taken/not-taken branch pair.
