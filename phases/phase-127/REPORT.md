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
| `src/interpreter.rs` | +65 −? | Added `return_value: Option<Value>`; tells expression statements and every loop form to stop unwinding once a return is pending; `run_finally_body` saves, restores or supersedes a pending return, and drops it when the cleanup itself fails; `call_user_function` saves the caller's return slot, captures the function's own return, restores the caller's slot, and answers the captured value. |
| `src/bytecode/vm.rs` | +188 −? | Added `pending_return`, `return_target` and `Exit::Returned`; `drive` surfaces a pending return, `step_frames` unwinds before continuing, `finish_top_for_return` runs `finally` bodies innermost-first and delivers to the nearest call frame, and `return_value` now finds that frame. A return in `finally` overrides the suspended one; a cleanup a failure deletes abandons its suspended return (`active_cleanups`/`aborted_cleanups`) instead of resuming it after an enclosing `catch`; `handle_failure` propagates `Exit::Returned` unchanged. |
| `src/formatter.rs` | +? −56 | Removed the old two-statement pair workaround and its split lines. A return now formats as one `give back` line at every nesting level, so the formatter settles on the new tree. |
| `bootstrap/compiler.rb` | +14 −5 | The stage-2 parser consumes the second `giveback` token with the first, keeping stage 1 and stage 2 byte-identical on the compiler itself and on every corpus program. Stale workaround comments were corrected. |
| `tests/return_unwind_test.rs` | new +625 | Sixteen tests, each run through both engines. |
| `tests/bytecode_vm_test.rs` | +18 −? | Step budgets corrected for the now-single `give back` statement; the return test asserts the rest of the block does not run. |
| `tests/formatter_test.rs` | +18 −? | The one-word `give`/`back 1` spellings are asserted to normalise to the two-word statement instead of being listed as self-formatting singletons. |
| `src/repl/mod.rs` | +2 −2 | Tree-walker failure column moves from `2:10` to `2:5`, where the call statement now begins; bytecode's `2:1` stays. |
| `corpus/functions-0008.expected` | 1 output | `first`/`second`, the corrected branch result. |
| `corpus/functions-0009.rb`, `.expected` | 2 | `count_down` returns its recursive answer; `count_down(3)` is `0`. |
| `corpus/functions-0010.expected` | 1 output | `fact(5)` is `120` instead of a depth error. |
| `corpus/nesting-0014.expected` | 1 output | Nested return answers `10` instead of a depth error. |
| `SPEC.md` | +5 | Documents that `give back`/`return` leave the function from a branch, loop, `try`, `catch` or `finally`, and gives the `max` answer examples. |
| `NATIVE.md`, `src/bytecode/format.rs` | line pins | Citation line numbers follow the shifted `vm.rs` and `interpreter.rs`; no assertion changed. |

The top-level behaviour is deliberately unchanged: a `return` with no enclosing
call frame still answers the value of the last statement, matching the previous
tree-walker contract. A valueless `give back`/`return` leaves the function with
`nothing`.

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

## Gates

| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --lib` | 725 passed, 0 failed |
| `cargo test --test return_unwind_test` | 16 passed, 0 failed |
| `cargo test --test bytecode_vm_test` | 72 passed, 0 failed |
| `cargo test --test loop_control_test` | 70 passed, 0 failed |
| `cargo test --test formatter_test` | 76 passed, 0 failed |
| `cargo test --test differential_test every_corpus_program` | 3 passed, 0 failed |
| `cargo test --test bootstrap_selfhost_test` | 32 passed, 0 failed |
| `cargo test --test bootstrap_ship_test` | 16 passed, 0 failed |
| Impacted suites (`call_depth`, `catch_binding`, `closure_capture`, `for_range`, `function_literal`, `method_map`, `might_fail`, `object_model`, `repeat_until`, `typed_catch`, `unless`) | 272 passed, 0 failed |
| Tooling suites (`formatter`, `tooling_grammar`, `redblue_suite`) | 269 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-127"` | clean |

This resumed pass re-ran `cargo fmt --all -- --check`, `cargo clippy
--all-targets -- -D warnings`, `cargo test --lib`, `cargo test --test
return_unwind_test`, `cargo test --test bytecode_vm_test`, `cargo test --test
differential_test every_corpus_program`, `cargo test --test
bootstrap_selfhost_test`, `cargo test --test formatter_test`, `cargo test --test
call_depth_test`, `cargo test --test closure_capture_test`, `cargo test --test
loop_control_test`, `cargo test --test typed_catch_test`, `cargo test --test
catch_binding_test`, and the preflight. The impacted and tooling counts above
were observed by the earlier resumed pass. `bootstrap_ship_test` was not re-run
locally because a previous 15-minute local attempt was still running, so its
count is the earlier observation rather than one from this pass. The full `cargo
test --all-targets` suite was not run, per the task instruction to use targeted
suites; every suite whose documented behaviour mentioned the old return semantics
was run and updated only where it asserted the old answer.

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
- The task instruction scoped verification to targeted suites, so the full
  `cargo test --all-targets` aggregate is not reported here; the dispatcher's
  `verify.sh` run remains the authority.
- `bootstrap_ship_test` was not completed in this pass because the local run was
  still executing at the 15-minute mark. The fixed-point self-host suite passed
  (32 tests) in this pass; the dispatcher re-runs both.

DONE
