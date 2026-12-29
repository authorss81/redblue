# Phase 217 — Per-turn scope for loop-body `set` bindings

## What changed
| File | Lines | What |
|---|---|---|
| src/interpreter.rs | +34 −0 | Tracks the innermost `for each` / `for ... from` turn scope, clears it across function calls, and binds a name first assigned with `set` inside that turn into the turn scope unless an outer local or global binding already exists. |
| src/bytecode/vm.rs | +85 −4 | Resolves a new plain `STORE` in a `for each` / `for ... from` turn to that turn's iteration scope, including `globals_only` frames, while existing locals and globals keep their targets; `store_target` and rollback agree with `bind`; adds a `globals_only` regression test. |
| tests/closure_capture_test.rs | +188 −5 | Rewrites `edge_a_body_local_set_is_read_live_by_both_engines` to the per-turn result and adds both-engine edge tests for `for each`, `for ... from`, missing-after-loop, outer updates, empty, singleton, `skip`/`break`, nested loops, and assigning a captured turn-local copy. |
| tests/constant_test.rs | +1 −0 | Declares the outer `from_loop` binding before the loop so the constant-shadowing test keeps assigning an existing outer binding now that body-first bindings are per-turn. |
| tests/multiple_assignment_test.rs | +88 −0 | Declares the outer `y` binding before the loop so the loop-variable-shadows-constant test keeps asserting the same result under per-turn body-local bindings, and adds both-engine multiple-assignment per-turn tests. |

## Tests added
| Test | Edge class covered |
|---|---|
| `edge_a_body_local_set_is_read_live_by_both_engines` (rewritten) | per-turn closure capture instead of late binding |
| `edge_body_local_for_each_closures_capture_each_turn` | finding reproduction, `for each` on both engines |
| `edge_body_local_for_range_closures_capture_each_turn` | `for ... from` per-turn capture |
| `edge_body_local_set_is_not_visible_after_the_loop` | failure assertion: `Unknown variable` after loop on both engines |
| `edge_body_local_set_updates_an_enclosing_binding` | assignment to an existing outer binding |
| `edge_body_local_empty_iterable_runs_no_turn` | empty iterable |
| `edge_body_local_singleton_turn_captures_its_closure` | singleton turn |
| `edge_body_local_skip_and_break_turns_capture_their_own_value` | `skip` / `break` turn transitions |
| `edge_body_local_nested_loops_capture_their_own_turns` | nested loops |
| `edge_body_local_closure_reads_and_assigns_its_turn_copy` | closure reads and assigns its captured turn-local copy |
| `a_globals_only_body_local_set_stays_in_the_turn_scope` | failure/side-effect assertion: body-local set does not write module globals |
| `edge_multiple_assignment_body_locals_capture_each_turn_on_both_vms` | multiple-assignment body-locals captured per turn on both engines |
| `edge_multiple_assignment_body_local_is_gone_after_the_loop_on_both_vms` | failure assertion: body-local multiple-assignment name is `Unknown variable` after the loop on both engines |
| `edge_multiple_assignment_body_updates_an_outer_binding_on_both_vms` | multiple assignment updates an enclosing binding while its new sibling stays per-turn |

## Edge-case matrix
- empty — covered: `edge_body_local_empty_iterable_runs_no_turn`
- singleton — covered: `edge_body_local_singleton_turn_captures_its_closure`
- boundary — covered: closure copy reads and assignments stay per call/turn
- out_of_bounds — N/A: no index or positional operation changed
- type_mismatch — N/A: no value type coercion or parameter validation changed
- numeric_boundary — N/A: no arithmetic or numeric parsing changed
- unicode — N/A: variable name resolution is unchanged for non-ASCII names; no text handling changed
- nesting_recursion — covered: `edge_body_local_nested_loops_capture_their_own_turns`
- duplicate_missing_keys — N/A: records and record keys are untouched
- malformed_input — N/A: lexer/parser input handling is untouched
- resource_limit — N/A: no loop/step/call limit changed; body-local scopes are released with the turn

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test` | 3108 passed, 0 failed |
| `cargo test --lib` | 1140 passed, 0 failed |
| `cargo test --lib globals_only_loop_tests` | 4 passed, 0 failed |
| `cargo test --test closure_capture_test` | 44 passed, 0 failed |
| `cargo test --test constant_test` | 20 passed, 0 failed |
| `cargo test --test multiple_assignment_test` | 44 passed, 0 failed |
| `cargo test --test for_range_test --test loop_control_test --test loop_instruction_test --test module_system_test --test bytecode_vm_test --test bytecode_test` | 53 + 86 + 31 + 71 + 12 + 84 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-217"` | pass (PREFLIGHT CLEAN, exit 0) |

## Invariants touched
- A name first bound by `set` inside a `for each` or `for ... from` turn now lives in that turn's scope on both engines and is not visible after the loop. Existing outer local/global bindings are still updated in place. No language surface or syntax changed.

## Known gaps / follow-ups
- Module-scope `module ... end` bodies keep their own module boundary and do not redirect new bindings into an enclosing loop turn scope.
