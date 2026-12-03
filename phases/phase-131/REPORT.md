# Phase 131 — Make `for each` refuse a non-list instead of silently running zero times

## What changed
| File | Lines | What |
|---|---|---|
| src/value.rs | +23 −3 | Added `expect_for_each_list`, the shared refusal both engines call; the `repeat` doc no longer cites the removed silent `for each` precedent |
| src/interpreter.rs | +11 −13 | The tree-walker validates the iterable before running the loop |
| src/bytecode/vm.rs | +12 −11 | `start_loop` validates the `GET_ITER` value through the same helper |
| src/bytecode/format.rs | +3 −3 | NATIVE.md line citations shifted by the added code |
| NATIVE.md | +6 −6 | Updated cited source lines after the additions |
| tests/loop_control_test.rs | +56 −11 | New refusal test; the old non-list case now asserts the error |
| tests/loop_bounds_test.rs | +21 −6 | The non-list iterable is a clean `Runtime` refusal, not zero turns |
| tests/bytecode_vm_test.rs | +139 −7 | Both-VM refusal/list tests; old silent fixtures now catch the refusal, and a golden assertion pins record field order |
| tests/test_loop_control.rb | +45 | Catchable refusal and nested non-list Redblue tests |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_for_each_over_a_non_list_is_refused | type mismatch: number, text, yes/no, nothing, record |
| edge_break_in_a_loop_over_a_non_list_is_refused | type mismatch; asserts a failure is produced |
| edge_type_mismatch_iterable_is_refused | type mismatch; asserts a clean `Runtime` failure |
| edge_for_each_over_a_non_list_is_refused_identically_on_both_vms | type mismatch: number, text, yes/no, nothing, record, object, function, builtin; nesting; differential |
| edge_for_each_over_lists_still_runs_identically_on_both_vms | empty, singleton, list of records, nested lists, bytes-as-list, differential |
| edge_record_fields_keep_declaration_order_on_both_vms | record order; explicit golden output instead of two-engine agreement on an error |
| loop_control_edge_a_non_list_for_each_is_a_catchable_error | Redblue catchability; record and number |
| loop_control_edge_a_nested_non_list_for_each_is_caught_without_a_turn | nesting/recursion; Redblue catchability |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --all-targets (full suite) | 3474 passed, 0 failed |
| cargo test --lib | 733 passed, 0 failed |
| cargo test --test loop_control_test | 71 passed, 0 failed |
| cargo test --test loop_bounds_test | 28 passed, 0 failed |
| cargo test --test bytecode_vm_test | 75 passed, 0 failed |
| cargo test --test differential_test | 85 passed, 0 failed |
| cargo test --test redblue_suite_test | 8 passed, 0 failed |
| cargo test --test bootstrap_selfhost_test | 50 passed, 0 failed (stage1 == stage2 fixed point still holds) |
| cargo test --test bootstrap_ship_test | 16 passed, 0 failed (shipped compiler fixed point) |
| cargo test --test wasm_test | 46 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-131 | PASS (diff checks only, no build; explicitly not a build gate) |

The full suite includes the fixed-point corpus that `bootstrap/compiler.rb`'s
`for each` depends on. The long-pole suites are also listed individually above:
50 self-host tests (including stage1 == stage2 byte identity), 16 ship tests
and 46 WASM tests, all with 0 failures, so the fixed point still holds after the
`for each` refusal.

## Invariants touched
- `for each x in <value>` now refuses every non-list value with a catchable
  `Runtime` error naming `for each` and the value's type. A list is unchanged:
  empty runs zero turns, singleton runs one.

## Edge-case matrix
- empty — covered: `edge_for_each_over_lists_still_runs_identically_on_both_vms`
- singleton — covered: the same test iterates a one-element list exactly once
- boundary — covered: empty and singleton are the list-length boundaries
- out_of_bounds — N/A: the change adds no indexing or position lookup
- type_mismatch — covered: number, text, yes/no, nothing, record all refused
- numeric_boundary — N/A: numbers are refused by type, not coerced or bounded here
- unicode — N/A: the iterable type check does not inspect text contents
- nesting_recursion — covered: inner non-list inside an outer `for each`, on both engines
- duplicate_missing_keys — N/A: records are refused whole; no field is read
- malformed_input — N/A: parsing is unchanged; only runtime iterable typing changed
- resource_limit — N/A: no new loop runs; the refusal happens before the body

## Known gaps / follow-ups
- None.
