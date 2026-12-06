# Phase 138 — Add Automatic Inline Execution Timing ([1.2ms]) to REPL Output

## What changed
| File | Lines | What |
|---|---|---|
| src/repl/commands.rs | +14 −0 | `Timing(Option<String>)` variant and `:timing [on\|off]` command-table entry |
| src/repl/measure.rs | +49 −0 | `timing_annotation` picks the largest unit (ns/µs/ms/s) the duration reaches, with round-safe unit boundaries |
| src/repl/mod.rs | +146 −3 | `.timing` preference, dispatch, refusal, and inline timing appended to each successful result |

## Reproduction before the change
```
$ printf '.timing on\n1 + 1\n.timing off\n' | ./target/debug/rb
>>> Unknown command 'timing'. Type :help for available commands.
>>> = 2
>>> Unknown command 'timing'. Type :help for available commands.
```
`:timing` did not exist and `1 + 1` was printed without a duration.

## Tests added
| Test | Edge class covered |
|---|---|
| timing_annotates_results_only_while_it_is_on | singleton / toggling; annotation present on, absent off |
| timing_stands_alone_for_a_line_that_produces_no_value | empty; a no-value line records its figure alone, with no spurious `= …` echo |
| edge_timing_rejects_an_unknown_argument | malformed input; invalid `.timing` word is refused by name |
| timing_reports_the_current_state_and_round_trips_on_and_off | singleton; bare `.timing` prints the state and follows the toggle both ways |
| edge_timing_survives_reset_on_both_sides | toggling; `:reset` preserves the timing preference on and off |
| timing_annotation_uses_the_largest_unit_the_duration_reaches | numeric boundary; zero, sub-millisecond, just-below-1s, exact 1s, and >1s units |

## Test matrix
| Row | Status |
|---|---|
| empty | covered — a line producing `nothing` records its timing on a standalone line with no `= …` echo |
| singleton | covered — a single evaluated line is annotated, and `.timing off` removes it |
| boundary | covered — the exact 1s unit boundary, just-below-1s, and a zero-length duration are pinned |
| out_of_bounds | N/A — no indexing or collection access is added |
| type_mismatch | N/A — the preference is a fixed on/off word, not a typed value |
| numeric_boundary | covered — zero, sub-ms (µs), just-below-1s, exact 1s, and >1s durations format in the right unit |
| unicode | N/A — the annotation is a fixed numeric suffix; the `µ` in `µs` is a unit glyph, not user text to parse |
| nesting_recursion | N/A — timing wraps the existing evaluator; no new nesting path |
| duplicate_missing_keys | N/A — no keyed data is added |
| malformed_input | covered — `edge_timing_rejects_an_unknown_argument` |
| resource_limit | N/A — timing adds one clock read and one short line per evaluation |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 775 passed, 0 failed (this fix round, including the no-value timing and reset-survival tests) |
| cargo test --test repl_test | 123 passed, 0 failed (this fix round, including the printed-state round-trip) |
| cargo test (full `--all-targets`) | not re-run on this exact tree by this fix round — the dispatcher runs the full gate immediately after handoff |
| rbops/verify.sh phase-138 | PASS (RBOPS_PREFLIGHT=1, diff-based; full build run by the dispatcher) |

## Invariants touched
- None. Existing `:time` / `:bench` and all language semantics are unchanged.

## Known gaps / follow-ups
- A line that produces no value has no result line, so its timing stands alone
  on the following line rather than being appended to a `= value` echo.
