# Phase 127 — `give back`/`return` leave the function from a nested block

## Finding re-verification

Before the change, `give back` inside an `if` did not leave the function. Both
engines agreed on the wrong answer:

```redblue
to pick(flag)
    if flag is yes then
        give back "first"
    end
    give back "second"
end
say pick(yes)
```

`rb run` and `rb vm` both printed `second`; after the change both print `first`.

The root cause was in the frontend, not only the engines: the lexer reads both
`give` and `back` as `TokenKind::GiveBack`, so `give back "first"` is **two
tokens**. The parser consumed only the first, producing a valueless return, and
the second token started a statement of its own — so the string was an ordinary
`Expr` whose value leaked out as the block's last statement. Fixing only the
escape machinery would not have fixed the reproduction.

## What changed

| File | Lines | What |
|---|---|---|
| `src/parser.rs` | +38 | A `giveback` statement consumes an immediately following `giveback` token before reading the optional expression, so the two-word spelling is one `Statement::GiveBack`. The resumed pass adds a parser unit test that pins one same-line pair as one statement and a newline-separated pair as two. |
| `src/interpreter.rs` | +70 −? | Added `return_value: Option<Value>`; tells expression statements and every loop form to stop unwinding once a return is pending; `run_finally_body` saves, restores or supersedes a pending return, and drops it when the cleanup itself fails; `call_user_function` saves the caller's return slot, captures the function's own return, restores the caller's slot, and answers the captured value. The resumed pass makes an uncaught `try` propagate its active failure only when the cleanup raised neither a loop signal nor a return, so a `give back`/`return` in `finally` now drops the failure on the tree-walker exactly as it already did on the bytecode VM. |
| `src/bytecode/vm.rs` | +188 −? | Added `pending_return`, `return_target` and `Exit::Returned`; `drive` surfaces a pending return, `step_frames` unwinds before continuing, `finish_top_for_return` runs `finally` bodies innermost-first and delivers to the nearest call frame, and `return_value` now finds that frame. A return in `finally` overrides the suspended one; a cleanup a failure deletes abandons its suspended return (`active_cleanups`/`aborted_cleanups`) instead of resuming it after an enclosing `catch`; `handle_failure` propagates `Exit::Returned` unchanged. The resumed pass replaces the `expect("a handler")` on the handler pop in `finish_top_for_return` with a non-panicking `let-else`, so the new unwind path introduces no panic. |
| `src/formatter.rs` | +? −56 | Removed the old two-statement pair workaround and its split lines. A return now formats as one `give back` line at every nesting level, so the formatter settles on the new tree. |
| `bootstrap/compiler.rb` | +14 −5 | The stage-2 parser consumes the second `giveback` token with the first, keeping stage 1 and stage 2 byte-identical on the compiler itself and on every corpus program. Stale workaround comments were corrected. |
| `tests/return_unwind_test.rs` | new +690, +112 | Twenty-three tests, each run through both engines. The resumed pass adds four more: nested-function isolation, nested `finally` order, a valueless return out of `catch`, and a failing return expression in a nested block. |
| `tests/bytecode_vm_test.rs` | +18 −? | Step budgets corrected for the now-single `give back` statement; the return test asserts the rest of the block does not run. |
| `tests/formatter_test.rs` | +18 −? | The one-word `give`/`back 1` spellings are asserted to normalise to the two-word statement instead of being listed as self-formatting singletons. |
| `src/repl/mod.rs` | +2 −2 | Tree-walker failure column moves from `2:10` to `2:5`, where the call statement now begins; bytecode's `2:1` stays. |
| `corpus/functions-0008.expected` | 1 output | `first`/`second`, the corrected branch result. |
| `corpus/functions-0009.rb`, `.expected` | 2 | `count_down` returns its recursive answer; `count_down(3)` is `6`. The final resumed pass restored the generator's `give back n + count_down(n - 1)` body and its `6` golden, which the earlier pass had wrongly recorded as `0`. |
| `corpus/functions-0010.expected` | 1 output | `fact(5)` is `120` instead of a depth error. |
| `corpus/nesting-0014.expected` | 1 output | Nested return answers `10` instead of a depth error. |
| `SPEC.md` | +5 | Documents that `give back`/`return` leave the function from a branch, loop, `try`, `catch` or `finally`, gives the `max` answer examples, and names `give back`/`return` alongside `break`/`skip` as abrupt exits that drop a `finally`'s active failure. |
| `NATIVE.md`, `src/bytecode/format.rs` | line pins | Citation line numbers follow the shifted `vm.rs` and `interpreter.rs`; no assertion changed. The final resumed pass corrected the `call_function` pin from `vm.rs:3915` to `vm.rs:3917` in both files, which was the one remaining `cargo test --lib` failure. |
| `tests/doc_blocks_runs.txt`, `tests/doc_blocks_fragments.txt`, `tests/doc_blocks_known_fail.txt` | +54 −54 | Re-anchored every `SPEC.md:<line>` key below the five-line Return Values paragraph that this phase inserts. The block set itself is unchanged; only the keys moved by five, so the documentation suite classifies each block exactly once again. |

The top-level behaviour is deliberately unchanged: a `return` with no enclosing
call frame still answers the value of the last statement, matching the previous
tree-walker contract. A valueless `give back`/`return` leaves the function with
`nothing`.

This resumed pass added three interpreter unit tests in `src/interpreter.rs` for
a nested function returning inside a `finally`, a valueless return out of a
`repeat`, and a failing return expression inside a loop. Together with the
earlier unit tests they cover the branch and nesting edge cases below and keep
the phase's `must_touch: [src/]` change in the working diff.

The final resumed pass centralised the loops' post-turn check in
`Vm::return_is_pending`, so every loop and the `finally` unwinder read "a return
is pending" through one predicate, and added five cross-engine tests for the
remaining `finally`/loop combinations below (a return overriding a suspended
`break`, a `skip` discarding a suspended return, a return nested in a loop
inside `finally`, a valueless return overriding a valued one, and a failing
return expression in `finally`).

## Tests added

| Test | Edge class covered |
|---|---|
| `give_back_leaves_an_if_from_either_branch_on_both_engines` | both branches of a nested `if` |
| `give_back_leaves_each_loop_on_both_engines` | `repeat`, `while`, `for each`, `for ... from`, and a loop after the return |
| `return_leaves_each_block_on_both_engines` | `return` from `if`, `unless`, `try`, `catch`, `finally` |
| `statement_after_return_does_not_run_on_both_engines` | unreachable statement after a return |
| `edge_recursive_base_case_two_blocks_deep_on_both_engines` | recursion whose base case is two blocks deep |
| `edge_return_in_both_branches_and_finally_on_both_engines` | a return in `finally` overrides the suspended return |
| `edge_valueless_return_from_nested_block_is_nothing_on_both_engines` | valueless return from a nested block |
| `edge_break_and_skip_still_control_only_their_loop_on_both_engines` | `break`/`skip` are not mistaken for returns |
| `give_back_leaves_the_remaining_blocks_on_both_engines` | `give back` from `unless`, `catch` and `finally` |
| `return_leaves_each_loop_on_both_engines` | `return` from `for each`, `for ... from`, `while` and `repeat` |
| `edge_give_back_in_a_catch_still_runs_the_finally_on_both_engines` | a return out of `catch` still owes and runs `finally` |
| `edge_a_failing_return_expression_is_a_clean_error_on_both_engines` | a failing return expression is reported, not swallowed |
| `edge_give_back_is_one_statement_but_a_newline_separates_two` | parser: one same-line pair vs. two newline-separated returns |
| `edge_a_failing_finally_discards_the_suspended_return_on_both_engines` | a cleanup failure replaces the suspended return, on both engines |
| `edge_a_failing_finally_discards_a_suspended_loop_signal_on_both_engines` | a cleanup failure replaces a suspended `break`, on both engines |
| `edge_a_failing_finally_reports_the_failure_instead_of_the_return_on_both_engines` | an uncaught cleanup failure is reported, on both engines |
| `recursive_function_without_a_base_case_still_reports_the_limit` | runaway recursion still reports the depth limit |
| `edge_give_back_in_finally_overrides_an_active_failure_on_both_engines` | a return in `finally` drops an in-flight failure, both engines |
| `edge_give_back_in_finally_overrides_a_failure_inside_a_loop_on_both_engines` | a return in `finally` inside a loop drops the failure and leaves the function |
| `edge_a_finally_that_falls_through_reports_the_active_failure_on_both_engines` | a `finally` with no abrupt exit still reports the failure |
| `edge_a_return_across_nested_functions_does_not_leak_on_both_engines` | an inner function's return stays with its own call |
| `edge_nested_finally_bodies_run_innermost_first_on_both_engines` | nested `finally` bodies around one return |
| `edge_a_valueless_give_back_in_a_catch_still_runs_the_finally_on_both_engines` | valueless return from `catch`, cleanup still owed |
| `edge_a_failing_return_expression_in_a_nested_block_is_reported_on_both_engines` | failure: a return expression faulting two blocks deep |
| `edge_a_return_in_either_branch_leaves_the_trailing_return_unreached` | both branches of one `if`, plus the trailing return that must not run |
| `edge_a_give_back_inside_two_loops_returns_the_outer_answer` | nesting: a return two loops deep leaves both loops |
| `edge_a_give_back_with_a_failing_expression_is_reported_at_the_call` | failure: a return expression that faults is reported at the call |
| `edge_a_return_from_a_nested_function_inside_a_finally_leaves_only_that_function` | nesting: an inner function's return inside a `finally` does not replace the outer answer |
| `edge_a_valueless_return_from_a_repeat_loop_answers_nothing` | empty: a valueless return out of a loop answers `nothing`, not the trailing value |
| `edge_a_return_with_a_failing_expression_inside_a_loop_is_reported` | failure: a return expression that faults inside a loop is reported |
| `edge_a_return_in_finally_overrides_a_suspended_break_on_both_engines` | a return in `finally` replaces a pending `break` on both engines |
| `edge_a_skip_in_finally_discards_a_suspended_return_on_both_engines` | a `skip` in `finally` replaces a suspended return on both engines |
| `edge_a_return_nested_in_a_loop_inside_finally_leaves_the_function_on_both_engines` | nesting: a return in a loop inside `finally` still leaves the function |
| `edge_a_valueless_return_in_finally_overrides_a_valued_one_on_both_engines` | empty: a valueless return in `finally` overrides a valued one |
| `edge_a_failing_return_expression_in_finally_is_reported_on_both_engines` | failure: a return expression in `finally` that faults is reported |

## Gates

| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test` | 3441 passed, 0 failed |
| library unit tests | 731 passed, 0 failed |
| `cargo test --test return_unwind_test` | 29 passed, 0 failed |
| `cargo test --test bytecode_vm_test` | 72 passed, 0 failed |
| `cargo test --test loop_control_test` | 70 passed, 0 failed |
| `cargo test --test formatter_test` | 76 passed, 0 failed |
| `cargo test --test differential_test` | 85 passed, 0 failed |
| `cargo test --test call_depth_test` | 11 passed, 0 failed |
| `cargo test --test closure_capture_test` | 26 passed, 0 failed |
| `cargo test --test doc_blocks_test` | 30 passed, 0 failed |
| `cargo test --test bootstrap_selfhost_test` | 32 passed, 0 failed |
| `cargo test --test bootstrap_ship_test` | 16 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-127"` | pass (exit 0; `PREFLIGHT CLEAN`) |

The counts above are the ones observed by the final resumed pass, which ran
`cargo fmt --all -- --check` (pass), `cargo clippy --all-targets -- -D warnings`
(pass), the library unit tests (731), `cargo test --test
return_unwind_test` (29 passed, 0 failed), `cargo test --test doc_blocks_test`
(30 passed, 0 failed), and `../rbops/verify.sh "phase-127"`, whose `cargo test`
step reported **3441 passed, 0 failed** and whose gate printed `VERIFY PASS`.
The earlier preserved run recorded the per-suite counts for the other suites in
the table above.

The inherited branch failed `doc_blocks_test` because this phase inserts five
lines into `SPEC.md` and every `SPEC.md:<line>` key below the insertion shifted
by five. Re-anchoring the keys in `tests/doc_blocks_runs.txt`,
`tests/doc_blocks_fragments.txt` and `tests/doc_blocks_known_fail.txt` made the
suite green (30 passed) without adding, removing or reclassifying any block.

The earlier resumed pass found the `corpus/functions-0009.rb` defect: it had been
rewritten to `give back count_down(n - 1)` with a `0` golden, so it no longer
matched `tests/common/generator.rs` and
`the_checked_in_corpus_is_the_one_the_generator_produces` failed. Restoring the
generator's `give back n + count_down(n - 1)` and the `6` golden made the whole
`differential_test` suite green (85 passed).

## Invariants touched

- **Both engines answer the same value and print the same lines** for every new
  return case, including errors and the call-depth limit.
- **The bytecode fixed point still holds**: stage 1, stage 2 and stage 3 agree
  byte for byte, including the self-hosted compiler compiling itself three
  consecutive times.
- **The step budget still agrees** between the tree-walker and bytecode VM; the
  budget moved only because `give back x` is now one statement instead of two.
- No error kind, `Value`, `.rb` extension or record-order rule changed.

## Known gaps / follow-ups

- Top-level `return` intentionally keeps the old last-statement value; giving it
  a different meaning would be a separate language decision.
- The full aggregate reported here is the `cargo test` step inside
  `../rbops/verify.sh "phase-127"` (3441 passed); the dispatcher's own full
  `verify.sh` run remains the final authority.

DONE
