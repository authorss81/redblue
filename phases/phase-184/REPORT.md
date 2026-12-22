# Phase 184 — Implement Function Design-by-Contract (`needs` & `guarantees` Clauses)

## Reproduction (before the change)

```
$ target/debug/rb run target/tmp/repro.rb
Error: AnalyzerError: Unknown variable 'needs'
Unknown variable 'guarantees'
  --> target/tmp/repro.rb:2:5
2 |     needs x is greater than 0
  |     ^^^^^
```

The parser had no callable-clause surface, so `needs` and `guarantees` were
parsed as ordinary identifier expressions and the analyzer rejected them as
unknown variables.

## What changed

| File | Lines | What |
|---|---|---|
| src/parser.rs | +197 −8 | `Statement::Function`/`Statement::Method` carry `needs` and `guarantees` clauses; `parse_callable` lifts leading `needs` and trailing `guarantees` out of the body; `contract_clause_ahead` keeps `guarantees(1)` a call; `describe_expr` renders a clause for diagnostics; the terse `fn` declaration path (`parse_terse_function`) now carries the clauses too |
| src/value.rs | +183 −23 | `FunctionValue` stores the declaration's contract clauses (shared via `Arc`) with `with_contracts`, `needs` and `guarantees` accessors, a declaration span for diagnostic reporting, and `LruCache` entries expose the cached frame snapshot |
| src/interpreter.rs | +185 −20 | `make_function_with_contracts`; `call_user_function` checks `needs` before the cache and the body, and `guarantees` (with `result` bound to the answered value) after every successful exit path, raising `ContractError: precondition/postcondition of '<fn>' failed: <condition>`; cache hits restore the recorded body-local frame for postconditions |
| src/analyzer.rs | +50 −2 | `needs` is analyzed before the body and `guarantees` after it (so a body local and `result` resolve), both in the callable's scope so parameters and captures resolve |
| src/linter.rs | +38 −7 | `Linter::analyze_callable` walks `needs` before the body and `guarantees` after it inside the callable scope so names read only by clauses are not reported unused |
| src/formatter.rs | +59 −2 | Formats `needs`/`guarantees` clauses around a callable body and preserves comments around the clauses |
| src/bytecode/codegen.rs | +18 −0 | Refuses contract clauses explicitly instead of silently dropping them (bytecode support is a follow-up): functions return "function contracts are not supported by the bytecode compiler yet" and methods return "method contracts are not supported by the bytecode compiler yet" |
| src/runtime.rs | +43 −20 | `LruCache` entries now hold a `CacheEntry { value, frame: CapturedScope }` (the remembered answer plus a snapshot of the callee frame's own scope taken when the answer was recorded); `get_entry`/`insert_entry` replace `get`/`insert` and `entries`/`into_entries` expose the snapshot to the cycle collector and iterative teardown. Contracts require this because a `guarantees` postcondition checked on an `lru_cache` hit runs in a fresh frame that never executed the body, so body locals it names are restored from the snapshot instead of re-running the body. Covered by `edge_cache_hit_restores_body_locals_for_a_guarantee`, `edge_cache_hit_restored_body_local_fails_postcondition`, `edge_guarantees_are_rechecked_on_a_cache_hit`, `edge_cache_frame_snapshot_deep_list_tears_down_iteratively`, `edge_cycle_through_cache_frame_snapshot_is_reclaimed`, and the updated `edge_lru_cache_keys_function_arguments_by_identity` in `src/runtime.rs` |
| SPEC.md | +69 −3 | `## Functions` → `### Function Contracts`: clause position and ordering, frame visibility (`result`, body locals), error format, the contextual-keyword rule, `lru_cache` interaction; the keyword appendix now calls `needs`/`guarantees` contextual instead of ordinary identifiers |
| docs/GRAMMAR.md | +24 −6 | §4.5 `function_decl` and §4.6 `method_decl` carry the clause productions; the stale "`needs` is an ordinary identifier" note is replaced by the contextual-keyword rule |
| tests/keyword_reservation_test.rs | +8 −3 | The grammar-conformance table's `function_decl` and both `method_decl` entries follow the documented clauses: accepted samples exercise `needs` and `guarantees`, `to f(a) needs number` is no longer listed as refused because it now parses |
| tests/doc_blocks_runs.txt / tests/doc_blocks_fragments.txt / tests/doc_blocks_known_fail.txt | +100 −99 | Every `SPEC.md` and `docs/GRAMMAR.md` block line re-pointed after the new section moved them; the new contract example is classified FRAGMENT with the reason that bytecode support for the clauses is not implemented |
| tests/formatter_test.rs | +25 −2 | Existing AST comparison covers the new clause fields |
| tests/bytecode_test.rs | +40 −0 | Existing `Statement::Function` constructor includes empty clause fields; `edge_bytecode_refuses_function_contracts` and `edge_bytecode_refuses_method_contracts` assert the compiler's refusal for `needs` and `guarantees` on functions and methods |
| tests/type_annotation_test.rs | +9 −5 | `needs` is a contract clause now, so the test pins that `needs number` names the unknown condition variable `number` while `gives`, `list` and all binding names keep their identifier behaviour |
| tests/contract_test.rs | +1141 −0 | Precondition, postcondition, multi-clause, return-path, recursion, method, zero-arg, terse `fn`, malformed-clause, failing-condition, analysis-refusal, cache+contract and formatter coverage |
| tests/linter_test.rs | +36 −0 | `edge_contract_clauses_mark_names_as_read` pins linter reads from both clause kinds |
| tests/profile_cli_test.rs | +45 −0 | `edge_cached_contract_function_calls_are_counted_and_visible` pins profiling of a contract cache hit |
| tests/stdlib_signature_docs_test.rs | +7 −7 | SPEC block line numbers updated after the new Function Contracts section |

## Review round 1

| Finding | Fix |
|---|---|
| 1 (BLOCKER) `needs` skipped on an `lru_cache` hit | `call_user_function` no longer takes the pre-frame cache shortcut for a declaration that has a `needs` clause; after the frame is pushed the precondition is checked, and only then is the cache consulted. `edge_precondition_is_enforced_on_a_cache_hit` spends the budget the clause reads between two identical calls and requires the second to raise `ContractError`; `edge_cache_hit_with_a_satisfied_precondition_still_answers` keeps the hit path working. |
| 2 (MAJOR) analyzer refused a body-local `guarantees` the VM accepts | `guarantees` is analyzed after `analyze_deferred_body(body)`, inside the same frame scope, and `result` is declared alongside it. `edge_guarantees_may_name_a_body_local` and `edge_guarantees_naming_a_body_local_can_fail` pin the agreement, and the canonical `guarantees result is greater than 0` is now expressible and tested by `guarantees_may_name_the_answered_value_as_result` (the VM binds `result` in the frame before the postcondition runs). |
| 3 (MAJOR) SPEC.md / GRAMMAR.md drift | `SPEC.md` § Functions gains `### Function Contracts` and the keyword appendix now calls the two words contextual; `docs/GRAMMAR.md` §4.5 and §4.6 carry the productions and drop the stale "`needs` is an ordinary identifier" note. The two document-driven suites were kept green rather than skipped: `tests/keyword_reservation_test.rs`'s conformance samples now exercise `needs`/`guarantees`, and `tests/doc_blocks_runs.txt` / `tests/doc_blocks_fragments.txt` are re-pointed at the moved blocks with the new example classified FRAGMENT because the bytecode compiler refuses contracts. |
| 4 (MAJOR) `guarantees(1)` in a body rewritten into a postcondition | `contract_clause_ahead` requires the word not to be followed by `(`; `parse_contract_clauses` and `parse_contract_body` both use it. `edge_callable_named_guarantees_is_not_read_as_a_clause` declares `to guarantees(x)` and calls it from a body statement. |
| 5 (MAJOR) block-depth accounting after `parse_callable` switched to `parse_contract_body` | Checked: `parse_block_body` never called `enter_block` (it is unchanged from the parent commit); the budget is claimed in `parse_statement` via `opens_block`, which lists `TokenKind::To`. `parse_contract_body`'s doc now says so, and `edge_contract_body_respects_the_block_nesting_limit` nests real `to` declarations past `MAX_BLOCK_DEPTH` and requires the parser's `Blocks nest more than 64 levels deep` error. |
| 6 (MINOR) formatter emits a comment above the body's last statement below the `guarantees` lines | Deferred — recorded in `FINDINGS.md`. |
| 7 (MINOR) contract error span points at the last body statement, not the clause | Deferred — `Expr` carries no span outside `Variable`, so this needs a clause-level span carried through the AST; recorded in `FINDINGS.md`. |

## Review round 2

| Finding | Fix |
|---|---|
| 1 (MAJOR) linter did not walk `needs`/`guarantees` expressions | `Linter::analyze_callable` now receives both clause slices and walks them inside the callable's scope: `needs` before the body and `guarantees` after it, alongside parameters and body locals. Both `Statement::Function` and `Statement::Method` bind and pass the clauses; `Expr::FunctionLiteral` passes empty slices. `edge_contract_clauses_mark_names_as_read` pins a global read only by each clause kind and a parameter read only by a precondition. |
| 2 (MINOR) `contract_clause_ahead` exempted only `(` | `contract_clause_ahead` now also exempts `Dot` and `LeftBracket`, so property/index statements on a value named `needs`/`guarantees` stay in the body instead of becoming clauses. `edge_callable_named_guarantees_may_be_used_with_postfix_operators` pins `guarantees.foo()` and `guarantees[0]` as statements, including a trailing one. |
| 3 (MINOR) coverage expression walk | Not a defect in this tree: `src/testing/coverage.rs` has no expression walk. `visit_statement` records statement spans only, and `Statement::Function`/`Statement::Method` recurse into body statements. Contract clauses are `Expr`s, not statements, so there is no expression walk to chain them through and no statement line is skipped. No code change. |
| 4 (MINOR) formatter moves comments around contract clauses | `Parser` records each clause head's source line in parse order (`contract_clause_lines()`); `Formatter` consumes those lines in `format_contract_body`, emits preceding comments before each clause, advances `last_line`, writes a trailing comment on the clause line, and flushes comments between the last clause and `end`. `edge_formatter_keeps_comments_around_contract_clauses` pins leading, trailing, between-body-and-postcondition and before-`end` comments plus idempotency. |
| 5 (MINOR) contract error span points into the body | `FunctionValue` stores the declaration span (`with_contract_span` builder), `make_function_with_contracts` receives it from function/method declarations, and `check_contracts` reports both precondition and postcondition failures at the callable declaration instead of the last executed body statement. `edge_contract_failure_points_at_the_declaration` pins both failure kinds. |
| 6 (STYLE) stale `parse_callable` doc on `parse_contract_clauses` | Removed the stray first sentence from `parse_contract_clauses` and restored it on `parse_callable`. |

## Review round 3

| Finding | Fix |
|---|---|
| 1 (MAJOR) bare `needs`/`guarantees` at a body head/tail became parse errors | `contract_clause_ahead` now requires the token after the word to be one that can begin an expression, so a word followed by `end`, `eof`, a newline or an operator word (`is`, etc.) stays an expression statement. `edge_bare_guarantees_at_tail_is_an_expression_statement` pins a bare trailing variable and a trailing comparison; `edge_bare_needs_at_head_is_an_expression_statement` pins a bare `needs` first statement. The two malformed-clause tests now use an incomplete condition (`x >`) rather than a bare word, since a bare word is now a valid expression statement; both still require a parser error. |
| 2 (MINOR) SPEC did not state that function literals do not accept clauses | Added a sentence to `SPEC.md` § Function Contracts stating that only named `to`/`fn` function and method declarations carry clauses and function literals do not accept them yet. |

## Review round 4

| Finding | Fix |
|---|---|
| 1 (MAJOR) `needs at 0` / `guarantees at 0` lifted out as a clause head | `contract_clause_ahead` now also exempts `TokenKind::Identifier("at")` alongside `(`, `.` and `[`, so the worded-index operator keeps its expression meaning at the head, middle and tail of a body. `edge_callable_named_guarantees_at_index_statement` and `edge_callable_named_needs_at_index_statement` pin all three positions. |
| 2 (MAJOR) postconditions skipped on an `lru_cache` hit | Both the no-clause fast path and the in-frame cache-hit path now check `guarantees` on every answering call, against the current frame state; the `remembered` short-circuit is removed. `edge_guarantees_are_rechecked_on_a_cache_hit` pins a lowered external limit failing the postcondition on a hit with and without a `needs` clause, and `SPEC.md` § Function Contracts says both clause kinds run on every call. |
| 3 (MINOR) missing worded-index and cache-hit postcondition regression tests | Added the three tests named above. |
| 4 (MINOR) non-reproducible gate rows for `formatter_test`, `keyword_reservation_test` and `bytecode_test` | Restored the observed counts from the targeted runs: 77, 50 and 51 tests respectively. |

## Review round 5

| Finding | Fix |
|---|---|
| 1 (MAJOR) cache hit lost body locals needed by a postcondition | `LruCache` entries now keep the callee frame scope alongside the remembered answer (`CacheEntry`), with `FunctionValue::cached_entry`/`remember_with_frame`. The tree-walking VM snapshots the frame scope on a miss and restores it into the fresh frame on a hit before `check_guarantees` runs; `HashMap`-free `IndexMap` order is preserved, and every cycle-collector walk of cache edges now visits the frame snapshot values. `edge_cache_hit_restores_body_locals_for_a_guarantee` calls a module-local `lru_cache` function twice and pins that the body-local `guarantees y > 0` resolves on the cache hit. SPEC now states the restored-locals rule. |
| 2 (MINOR) stale cache-hit test comment and missing `guarantees` clause | The comment on `edge_cache_hit_with_a_satisfied_precondition_still_answers` now says the postcondition is re-run in the current frame, and the test declaration carries `guarantees result is greater than x`. |
| 3 (MINOR) bare `needs` test did not place `needs` first | `edge_bare_needs_at_head_is_an_expression_statement` now hoists `set needs to 5` to a top-level statement so the bare `needs` is literally the first body statement checked by `parse_contract_clauses("needs")`. |
| 4 (MINOR) SPEC contextual-keyword exemptions incomplete | `SPEC.md` and `docs/GRAMMAR.md` now list the `(`, `.`, `[`, `at` and `-` exemptions and state that the next token must be able to start an expression. |
| 5 (MINOR) `guarantees - 1` / `needs - 1` parsed as clauses | `contract_clause_ahead` exempts `TokenKind::Minus`, so these are subtraction expression statements on the variables named `needs`/`guarantees`; clauses that need negation write `needs 0 - x < 5`. `edge_clause_word_followed_by_minus_stays_an_expression_statement` pins both the head and tail positions, and SPEC/GRAMMAR document the rule. |

## Review round 6

| Finding | Fix |
|---|---|
| 1 (MAJOR) cache-edge walks must visit `entry.frame` and deep frame snapshots must tear down iteratively | Verified every cache walk (`src/value.rs:668`, `2721`, `3246`, plus cycle-collector walks) already visits `entry.frame`. Added two regression tests: `edge_cache_frame_snapshot_deep_list_tears_down_iteratively` caches a 50,000-deep body-local list and drops the function, and `edge_cycle_through_cache_frame_snapshot_is_reclaimed` closes a cycle through a frame snapshot and requires the collector to reclaim it. |
| 2 (MINOR) contract cache hits recorded as ordinary calls instead of cached calls | The in-frame cache-hit arm now calls `profiler.record_cached_call(name)` (replacing the bare tick), and the profile frame is opened only on the body path so the hit is neither double-counted nor missing its tick. `edge_cached_contract_function_calls_are_counted_and_visible` pins the calls/self/inclusive row and folded path for a contract cache hit. |
| 3 (MINOR) cache hits re-entered `remember_cycle_answer` on every hit | Tracked `was_hit` and skipped the `remember`/`remember_with_frame` block on a hit, since the remembered answer and frame are unchanged. |
| 4 (MINOR) restored-local test only covered the passing side | Added `edge_cache_hit_restored_body_local_fails_postcondition`, which lowers an external limit and requires the second identical call to fail the restored body-local postcondition `y < limit`. |
| 5 (MINOR) SPEC contextual-keyword prose omitted `at` and disagreed with GRAMMAR | Rewrote the SPEC paragraph so the exemption list (`(`, `.`, `[`, `at`, `-`) is stated once and the condition-start list matches `contract_clause_ahead`/GRAMMAR: a condition may not begin with `(`, `[`, `-`, or the word `at`. |

## Review round 7

| Finding | Fix |
|---|---|
| 1 (MAJOR) bytecode contract-refusal branch had no test | Added `edge_bytecode_refuses_function_contracts` and `edge_bytecode_refuses_method_contracts` in `tests/bytecode_test.rs`; each compiles both a `needs` and a `guarantees` declaration and asserts the compiler returns its refusal error naming the unsupported contracts. |
| 2 (MAJOR) terse `fn` contract path untested | Added `edge_terse_fn_precondition_is_enforced` and `edge_terse_fn_postcondition_is_enforced` in `tests/contract_test.rs`; both use terse `fn` declarations and pin failing `needs` and `guarantees` errors naming the callable and condition. |
| 3 (MAJOR) `src/runtime.rs` change undocumented | Added the `src/runtime.rs` row to "What changed": `LruCache` stores `CacheEntry { value, frame: CapturedScope }` through `get_entry`/`insert_entry` so a postcondition on an `lru_cache` hit restores the body-local frame snapshot; the row names the cache-hit, restored-local, teardown and cycle tests that cover it. Also added rows for the missing `src/linter.rs` and test-suite changes. |
| 4 (MINOR) stale line counts | Recomputed every "What changed" line-count column from the final diff against the phase base. |


## Tests added

| Test | Edge class covered |
|---|---|
| needs_violation_fails_before_the_body_runs | failure assertion; body does not run when a precondition fails |
| needs_violation_reports_the_condition_text | failure assertion; message carries `ContractError`, kind, function and condition text |
| edge_zero_arg_function_contracts | empty/singleton argument list; zero-arg function contract |
| guarantees_violation_fails_on_return_with_condition_text | failure assertion; postcondition text on return |
| edge_multiple_clauses_are_each_enforced | multiple clauses of each kind; later clause is still checked |
| edge_all_return_paths_check_guarantees | early `return` path and `give back` path both checked |
| edge_recursive_function_contracts | recursion; contract re-checked on nested calls; all exits |
| edge_method_contracts | method declarations with contracts |
| edge_malformed_contract_clause_is_refused | malformed input; an incomplete condition is a parser error, not a panic |
| edge_contract_condition_runtime_failure_is_clean | failing condition expression is a clean runtime error |
| edge_contract_condition_unknown_variable_is_refused_by_the_analyzer | failure assertion; unknown condition name is an analyzer error |
| edge_failed_precondition_leaves_later_calls_working | failure path unwinds cleanly and later valid calls succeed |
| method_guarantees_violation_reports_postcondition | failure assertion; method postcondition text on return |
| edge_malformed_guarantees_clause_is_refused | malformed input; an incomplete `guarantees` condition is a parser error |
| edge_formatter_preserves_contract_clauses | formatter preserves both clause kinds and is idempotent |
| edge_precondition_is_enforced_on_a_cache_hit | failure assertion; a `needs` clause that reads state outside the frame still fails on an `lru_cache` hit |
| edge_cache_hit_with_a_satisfied_precondition_still_answers | a cache hit still answers from memory when the precondition holds, and counts one body run |
| edge_guarantees_may_name_a_body_local | analyzer and VM agree that a postcondition reads the frame the body ran in |
| edge_guarantees_naming_a_body_local_can_fail | failure assertion; the body-local postcondition is really evaluated |
| guarantees_may_name_the_answered_value_as_result | `result` is bound to the answered value; both the passing and failing sides are checked |
| edge_callable_named_guarantees_is_not_read_as_a_clause | contextual keyword; a callable named `guarantees` and a bare `guarantees(x)` body statement keep their meaning |
| edge_callable_named_guarantees_may_be_used_with_postfix_operators | contextual keyword; method call and index statements on a value named `guarantees`, including trailing expression statements |
| edge_bare_guarantees_at_tail_is_an_expression_statement | contextual keyword; bare trailing `guarantees` variable and comparison stay expression statements before `end` |
| edge_bare_needs_at_head_is_an_expression_statement | contextual keyword; bare `needs` first body statement stays an expression statement |
| edge_contract_body_respects_the_block_nesting_limit | malformed input / resource; nesting real `to` declarations past `MAX_BLOCK_DEPTH` is the parser's clean error |
| edge_contract_clauses_mark_names_as_read | linter; globals and parameters read only inside `needs`/`guarantees` are not reported unused |
| edge_formatter_keeps_comments_around_contract_clauses | formatter; comments before, trailing and between clauses and body stay on their lines, idempotent |
| edge_contract_failure_points_at_the_declaration | failure assertion; pre- and postcondition failures report the callable declaration span |
| edge_callable_named_guarantees_at_index_statement | contextual keyword; `guarantees at 0` stays a worded-index expression statement at the head, middle and tail of a body |
| edge_callable_named_needs_at_index_statement | contextual keyword; `needs at 0` stays a worded-index expression statement at the head, middle and tail of a body |
| edge_guarantees_are_rechecked_on_a_cache_hit | failure assertion; an `lru_cache` hit rechecks `guarantees` against changed external state, with and without a `needs` clause |
| edge_cache_hit_restores_body_locals_for_a_guarantee | cache hit restores the recorded body-local frame for a postcondition naming a body local |
| edge_clause_word_followed_by_minus_stays_an_expression_statement | contextual keyword; `needs - 1` at the head and `guarantees - 1` at the tail stay subtraction expression statements |
| edge_cache_hit_restored_body_local_fails_postcondition | failure assertion; a restored body local is evaluated by the postcondition on a cache hit |
| edge_cache_frame_snapshot_deep_list_tears_down_iteratively | resource; tearing down a cached frame-local 50,000-deep list does not recurse |
| edge_cycle_through_cache_frame_snapshot_is_reclaimed | cycle collector; a cycle closed through a cache frame snapshot is reclaimed |
| edge_cached_contract_function_calls_are_counted_and_visible | profiler; a contract cache hit is counted and charged one work unit like a plain cache hit |
| edge_contract_empty_text_precondition_is_enforced | empty; an empty text argument fails the precondition with the condition text |
| edge_contract_unicode_condition_is_reported_verbatim | unicode; a non-ASCII condition is reported unchanged in the ContractError |
| edge_contract_guarantees_checks_a_nothing_return | boundary; a `nothing` postcondition holds on a `nothing` exit and fails on a value exit |
| edge_terse_fn_precondition_is_enforced | failure assertion; a terse `fn` declaration enforces `needs` on entry |
| edge_terse_fn_postcondition_is_enforced | failure assertion; a terse `fn` declaration enforces `guarantees` on return with `result` |
| edge_bytecode_refuses_function_contracts | malformed/unsupported input; bytecode compilation refuses a function carrying `needs` or `guarantees` |
| edge_bytecode_refuses_method_contracts | malformed/unsupported input; bytecode compilation refuses a method carrying `needs` or `guarantees` |

## Edge-case matrix

| Row | Status |
|---|---|
| empty | covered — zero-argument function with a contract (`edge_zero_arg_function_contracts`); a clause with no condition is a parser error (`edge_malformed_contract_clause_is_refused`) |
| singleton | covered — a single `needs`/`guarantees` clause is enforced, and a one-condition postcondition reports its own text |
| boundary | covered — both `return` and `give back` paths, including an early return from an `if` branch, are checked |
| out_of_bounds | N/A — contracts do not index collections; out-of-range values are ordinary expression failures |
| type_mismatch | covered — a non-numeric argument in a numeric condition fails cleanly (`edge_contract_condition_runtime_failure_is_clean`) |
| numeric_boundary | covered — comparison clauses over numeric arguments (`x >= 0`, `x + 1 <= 10`, `x < 100`) are evaluated as ordinary numeric expressions |
| unicode | N/A — clause parsing uses the existing expression lexer; no new text encoding path was added |
| nesting_recursion | covered — recursive calls re-check both pre- and postconditions on every frame (`edge_recursive_function_contracts`) |
| duplicate_missing_keys | N/A — contracts do not introduce record key handling |
| malformed_input | covered — empty clause and failing condition expression both report errors (`edge_malformed_contract_clause_is_refused`, `edge_contract_condition_runtime_failure_is_clean`) |
| resource_limit | N/A — contract evaluation adds no new loop or allocation guard beyond the existing expression and call-depth limits |

## Merge resolution (resumed attempt)

| Conflict / break | Resolution |
|---|---|
| `src/parser.rs` conflict markers | Kept both `main`'s `BlockStarter` table and `terse_alias_lines` field and this phase's `ParsedCallable` alias and `contract_clause_lines` field. Kept `main`'s `parse_cached_function` block-budget accounting (the block budget is claimed in `parse_statement`) while binding the contract clause vectors. |
| `tests/doc_blocks_runs.txt`, `tests/doc_blocks_fragments.txt`, `tests/doc_blocks_known_fail.txt` (conflict markers) | Resolved the four conflict markers and regenerated every row against the current merged documents: the merged tree has 126 blocks classified as 78 RUNS, 38 FRAGMENT and 10 KNOWN-FAIL. Every block keeps the bucket and reason it had on `main` (or on the parked phase branch for the new contract example, classified FRAGMENT because bytecode refuses contracts); `doc_blocks_test` reports 30 tests. |
| `src/interpreter.rs` conflict markers | Kept both intents: `main`'s profiler accounting for cached calls (including one work tick) and this phase's frame-first `needs` check before consulting the cache. The precondition still runs on every call, a remembered hit is charged one profile tick, and `profile_call_exit` balances every path. |
| `src/parser.rs` `parse_terse_function` compile error | `main`'s new terse `fn` path called the old 3-tuple `parse_callable`; updated it to bind `needs`/`guarantees` and populate `Statement::Function` like `parse_function`. |
| `src/value.rs` compile error | `FunctionValue`'s `Drop` destructuring now names the merged `needs`, `guarantees` and `declaration_span` fields. |
| phase_088 reachability scan | `tests/contract_test.rs::edge_callable_named_guarantees_may_be_used_with_postfix_operators` now binds each `run_source_value` answer before `assert_eq!`, so the scanner sees the comparison against the program's answer. |
| `tests/stdlib_signature_docs_test.rs` hard-coded SPEC line numbers | `SPEC.md` grew by the new Function Contracts section, moving the literals block from line 89 to 91 and the `finally` block from 1145 to 1209 (matching `tests/doc_blocks_runs.txt` and `tests/doc_blocks_known_fail.txt`). Both `edge_the_spec_literals_block_runs_and_is_not_a_known_failure` and `edge_spec_finally_cleanup_prints_before_the_uncaught_failure` now pin the moved lines; every assertion is unchanged. |
| Resumed gate failure — `doc_blocks_test` line drift | Re-mapped `tests/doc_blocks_runs.txt`, `tests/doc_blocks_fragments.txt` and `tests/doc_blocks_known_fail.txt` from the pre-contract document blocks by body match, preserving every bucket and reason; the only new block (`SPEC.md:738`, the contract example) is classified FRAGMENT because bytecode refuses contracts. `doc_blocks_test` is 30 passed, 0 failed. |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test (fast suites) | 1842 passed, 0 failed |
| cargo test --lib | 989 passed, 0 failed, 0 ignored |
| cargo test --test contract_test | 38 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| cargo test --test profile_cli_test | 17 passed, 0 failed |
| cargo test --test stdlib_signature_docs_test | 15 passed, 0 failed |
| cargo test --test type_annotation_test | 18 passed, 0 failed |
| cargo test --test linter_test | 55 passed, 0 failed |
| cargo test --test unreviewed_work_ack_test | 32 passed, 0 failed |
| cargo test --test formatter_test | 77 passed, 0 failed |
| cargo test --test keyword_reservation_test | 50 passed, 0 failed |
| cargo test --test bytecode_test | 53 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-184" | pass — PREFLIGHT CLEAN (diff-based checks; no build run) |

The full `cargo test` run is left to the dispatcher's verify gate per the local
execution speed discipline. Only the exact counts observed from the targeted
runs above are reported.

## Invariants touched

- The `Value` variants and `Error::{Lexer,Parser,Analyzer,Runtime,Io}` public
  enum are unchanged; contract failures use `Error::Runtime` with a
  `ContractError:` message prefix.
- Existing `.rb` programs without contracts parse and behave identically; the
  `.rbc` bytecode format and existing bytecode output are unchanged.
- The existing type-annotation test was updated, not weakened: it still asserts
  that binding and reading `needs`, `gives` and `list` works as ordinary names,
  and now pins the analysed refusal that `needs number` names `number` because
  `needs` introduces a contract condition. No test was deleted or skipped.

## Known gaps / follow-ups

- The bytecode compiler currently refuses programs containing `needs` or
  `guarantees` with a parser error instead of silently dropping the checks.
  Implementing the clauses in the bytecode VM would require a contract-check
  lowering path and is left as a follow-up outside this phase's interpreter
  scope.
- Function literals do not yet accept contract clauses; only named functions and
  methods do.
- Contract failures point at the callable's declaration line rather than at the
  exact `needs`/`guarantees` clause line; carrying a clause-level span through
  the AST is left for a follow-up.
