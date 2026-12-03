# Phase 128 — Capture `for each` and `for ... from` loop variables in closures that escape the loop on the bytecode VM

## What changed
| File | Lines | What |
|---|---|---|
| src/bytecode/vm.rs | +96 −8 | `Loop` now owns a per-turn scope for `for each` / `for each from`; each turn reuses that scope, clearing the previous turn's binding, and leaving the loop removes it (deferred while a `finally` the exit passed through still runs). A write to the loop variable in a `globals_only` module frame lands in that scope rather than in the globals its reads look past. The scope holds the loop variable only; a body-local `set` keeps the enclosing/global target both engines give it. |
| src/bytecode/format.rs | +4 −4 | Updated the line citations the native-study test checks after `vm.rs` moved. |
| tests/closure_capture_test.rs | +172 −4 | Added a both-engine harness and the loop-capture edge cases, including a module-body loop that assigns its own variable, a `skip` that replaces the turn scope, and a body-local `set` that both engines read live. |
| NATIVE.md | +5 −5 | Updated the `vm.rs` line citations the native-study test checks. |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_a_closure_declared_in_a_loop_captures_that_iteration | singleton / nesting; now runs on both engines |
| edge_a_for_range_closure_captures_that_iteration | boundary (`for ... from`) on both engines |
| edge_two_closures_from_different_iterations_keep_their_own_values | two distinct captures on both engines |
| edge_a_closure_assigns_only_its_own_captured_loop_variable | type/state: assignment touches only the call's copy |
| edge_an_empty_iterable_declares_no_loop_closure | empty iterable |
| edge_a_break_before_the_closure_is_declared_leaves_no_capture | break before declaration |
| edge_a_module_loop_that_assigns_its_own_variable_keeps_the_turn | module-body loop assigning its own variable, on both engines |
| edge_a_skip_replaces_the_iteration_scope | `skip` / continue replacing the per-turn scope, on both engines |
| edge_a_loop_variable_is_not_visible_after_the_loop | asserts a failure on both engines |
| edge_a_body_local_set_is_read_live_by_both_engines | body-local `set` stays live on both engines, so parity is pinned |
| a_globals_only_loop_variable_write_stays_in_the_turn_scope (lib) | module-file `globals_only` frame writes the loop variable into its turn scope |
| a_globals_only_loop_closure_captures_the_turn (lib) | module-file `globals_only` frame escapes closures over the turn's loop variable |

Before the fix, three loop-capture tests failed
(`edge_a_for_range_closure_captures_that_iteration`,
`edge_two_closures_from_different_iterations_keep_their_own_values`,
`edge_a_closure_assigns_only_its_own_captured_loop_variable`). After the fix the
whole closure-capture suite is green.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib --test closure_capture_test --test bytecode_vm_test --test loop_control_test --test for_range_test --test loop_instruction_test --test bytecode_test | 1004 passed, 0 failed |
| cargo test --test differential_test | 85 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-128 | pass |

## Edge-case matrix
| Row | Status |
|---|---|
| empty | covered — empty iterable declares no closure |
| singleton | covered — one-element loop and one captured value |
| boundary | covered — `for ... from` bounds and last value |
| out_of_bounds | N/A — the change only scopes loop bindings; indexing is untouched |
| type_mismatch | N/A — no new value conversion; the tree-walker and VM share the same loop type checks |
| numeric_boundary | N/A — range arithmetic is unchanged |
| unicode | N/A — no new text handling; capture is value-copy only |
| nesting_recursion | covered — existing closure nesting tests plus loop scopes nested by frame |
| duplicate_missing_keys | N/A — records are untouched |
| malformed_input | N/A — compiler input handling is untouched |
| resource_limit | covered — the per-turn scope is reused on the common path; at most one map per turn is allocated on the `skip` path, where the prior turn's scope has been dropped; iteration and step budgets unchanged |

## Invariants touched
- The loop statement's variable is per-turn on both engines: `for each` and
  `for ... from` still bind their variable each turn, and a closure escaping a
  turn now keeps that turn's value on the bytecode VM, matching the tree-walker.
- The per-turn scope holds the loop variable and nothing else. A name first
  assigned inside a loop body with `set` is not the loop's variable: both
  engines resolve it to the enclosing or global scope where it already lives, so
  a closure over it reads the last write rather than a per-turn copy. This is
  pinned on both engines and is not claimed as a new per-turn-scope invariant.
- A `globals_only` module-file frame keeps the loop variable local to the turn
  even though its plain writes otherwise reach the globals. That frame's
  body-local `set` still reaches the globals, which is the narrow remaining gap
  below; it does not change the loop variable's capture.

## Known gaps / follow-ups
- A `globals_only` module-file frame still writes a name first assigned inside a
  loop body with `set` to the globals, so the VM's per-turn scope contains only
  the loop variable. Top-level loops do not diverge — both engines leave such a
  body-local name in the enclosing/global scope, as
  `edge_a_body_local_set_is_read_live_by_both_engines` pins. Module-file
  top-level loops are not executed by either module loader today, so this is
  latent rather than observable; it is recorded in
  `phases/phase-128/FINDINGS.md` and as `F-128-01` in
  `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md`.
