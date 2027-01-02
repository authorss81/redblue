# Phase 347 — Resolve F-018-04: failing cleanup on a pending `break`/`skip`

## Diagnosis
The tree-walking engine already saved and restored `loop_control` across function calls and cleared it when a turn failed, so its behavior matched the language contract. The bytecode VM had a remaining path where the two engines disagreed: when a `break` or `skip` was pending and its `finally` raised a failure that was caught by a `try` written *inside* the same loop, `run_finally` drove the cleanup through a nested `drive`. The enclosing `try`'s handler remained reachable during that nested drive and caught the cleanup failure, returning `Ok(Exit::Finished)`. `prepare_exit` then continued the original loop jump and `leave_owned_loop`/`turn_over_to` overrode the position the handler had selected, either ending the loop early or discarding the code after the handler.

`run_finally` now raises `handler_floor` and `guard_floor` to the current stacks while the cleanup frame is driven, restoring them afterward. Handlers and guards written inside the cleanup body push above those floors and still handle their own failures, while a failure escaping the cleanup returns as `Err` so the abrupt exit is abandoned before the handler that caught it decides where execution goes next. This mirrors the tree-walking engine's rule that a failed turn clears the pending signal.

## What changed
| File | Lines | What |
|---|---|---|
| src/bytecode/vm.rs | +13 −0 | `run_finally` floors enclosing handlers/guards while driving a cleanup frame and restores the previous floors afterward, so cleanup failures propagate as `Err` to abandon a pending `break`/`skip`. |
| tests/return_unwind_test.rs | +187 −0 | Added both-engine regression tests for a failing `finally` on a pending `break`, on a pending `skip`, an uncaught cleanup failure on a pending `break`, `might fail` guards outside and inside a failing cleanup, and a failing cleanup on a pending `give back`/`return` caught by a same-frame handler; the break test also crosses a helper-function call boundary. |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | +1 −1 | Marked F-018-04 `[RESOLVED by phase-347]`, re-anchored the resolution at `src/bytecode/vm.rs:9689-9695` (`handler_floor`/`guard_floor`), and noted that `src/interpreter.rs` was not modified in this phase. |
| phases/phase-347/REPORT.md | +52 −0 | This report. |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_a_failing_finally_on_a_break_is_caught_inside_the_loop_and_the_loop_continues_on_both_engines | nesting / cleanup failure crosses a helper call boundary while a `break` is pending and is caught inside the loop |
| edge_a_failing_finally_on_a_skip_is_caught_inside_the_loop_and_the_loop_continues_on_both_engines | boundary / pending `skip` is replaced by a failing cleanup caught inside the loop |
| edge_an_uncaught_failing_finally_on_a_break_is_reported_on_both_engines | failure assertion / uncaught cleanup failure is reported on both engines and neither runs code after the loop |
| edge_a_might_fail_enclosing_a_try_finally_takes_the_cleanup_failure_on_both_engines | guard floor / an enclosing `might fail` still discards a failure raised by the enclosed call's `finally` |
| edge_a_might_fail_inside_a_failing_cleanup_takes_its_own_failure_on_both_engines | guard grouping / a `might fail` written inside a cleanup sits above the floor and catches its own failure |
| edge_a_failing_finally_on_a_pending_give_back_is_caught_by_a_same_frame_handler_on_both_engines | boundary / a failing cleanup on a pending `give back`/`return` is caught by a handler in the same frame and the return does not resume |

## Edge-case matrix
- empty — N/A: no collection, text, or optional-value emptiness path changed; the existing empty-loop/finally coverage is unchanged.
- singleton — N/A: no new singleton-specific path; loops used in tests have three turns and the failure occurs on the first turn.
- boundary — covered by `edge_a_failing_finally_on_a_skip_is_caught_inside_the_loop_and_the_loop_continues_on_both_engines` (the failing cleanup replaces a pending loop-control signal at the turn boundary).
- out_of_bounds — N/A: no indexing or bounds arithmetic changed.
- type_mismatch — N/A: no value type coercion or acceptance changed.
- numeric_boundary — covered indirectly by the cleanup failure `1 / 0` (division by zero) in all three new tests; no numeric computation itself changed.
- unicode — N/A: no text handling changed.
- nesting_recursion — covered by `edge_a_failing_finally_on_a_break_is_caught_inside_the_loop_and_the_loop_continues_on_both_engines` (nested `try`/`finally`/`catch` inside a loop, inside a function, with a helper call from `finally`).
- duplicate_missing_keys — N/A: no record-key behavior changed.
- malformed_input — N/A: no parser or input-validation behavior changed.
- resource_limit — N/A: no resource limits changed; the handler/guard floors are restored on every cleanup exit path.
- function_call_boundary — covered by the helper `boom()` called from `finally` in the break test while a pending `break` is unwinding.
- guard_scope — covered by `edge_a_might_fail_enclosing_a_try_finally_takes_the_cleanup_failure_on_both_engines` (guard outside the `finally`) and `edge_a_might_fail_inside_a_failing_cleanup_takes_its_own_failure_on_both_engines` (guard inside it). No pre-existing `might fail`+`finally` test pinned either failing-cleanup transition; the only prior `might fail`+`try/finally` test had a successful cleanup.
- same_frame_handler — covered by `edge_a_failing_finally_on_a_pending_give_back_is_caught_by_a_same_frame_handler_on_both_engines`, which pins both `give back` and `return` unwinds caught by a handler in the same frame.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1275 passed, 0 failed |
| cargo test --test return_unwind_test | 35 passed, 0 failed |
| cargo test --test bytecode_vm_test | 86 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-347" | PREFLIGHT CLEAN — phase-347 (3 rust tests, 3 edge tests, 3 failure-asserting tests) |

## Invariants touched
- `run_finally` in the bytecode VM now floors enclosing handlers (`src/bytecode/vm.rs:9691`) and guards (`src/bytecode/vm.rs:9692`) while a cleanup frame is driven and restores the enclosing floors afterward (`src/bytecode/vm.rs:9694-9695`); a handled cleanup failure no longer lets the original `break`/`skip` jump overwrite the handler's continuation, while a `might fail` inside the cleanup still catches its own failure and an enclosing `might fail` still recovers from the cleanup failure once the floor is restored.
- Language surface, value variants, error types, syntax, and the tree-walking engine are unchanged.

## Known gaps / follow-ups
- None in scope. The prior tree-walking fix for `loop_control` save/restore across call boundaries remains intact and is now pinned together with the bytecode cleanup path by the new both-engine tests.
