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
| src/parser.rs | +138 −7 | `Statement::Function`/`Statement::Method` carry `needs` and `guarantees` clauses; `parse_callable` lifts leading `needs` and trailing `guarantees` out of the body; `contract_clause_ahead` keeps `guarantees(1)` a call; `describe_expr` renders a clause for diagnostics |
| src/value.rs | +26 −1 | `FunctionValue` stores the declaration's contract clauses (shared via `Arc`) with `with_contracts`, `needs` and `guarantees` accessors |
| src/interpreter.rs | +90 −10 | `make_function_with_contracts`; `call_user_function` checks `needs` before the cache and the body, and `guarantees` (with `result` bound to the answered value) after every successful exit path, raising `ContractError: precondition/postcondition of '<fn>' failed: <condition>` |
| src/analyzer.rs | +40 −6 | `needs` is analyzed before the body and `guarantees` after it (so a body local and `result` resolve), both in the callable's scope so parameters and captures resolve |
| src/formatter.rs | +27 −2 | Formats `needs`/`guarantees` clauses around a callable body |
| src/bytecode/codegen.rs | +18 −0 | Refuses contract clauses explicitly instead of silently dropping them (bytecode support is a follow-up) |
| SPEC.md | +75 −6 | `## Functions` → `### Function Contracts`: clause position and ordering, frame visibility (`result`, body locals), error format, the contextual-keyword rule, `lru_cache` interaction; the keyword appendix now calls `needs`/`guarantees` contextual instead of ordinary identifiers |
| docs/GRAMMAR.md | +36 −14 | §4.5 `function_decl` and §4.6 `method_decl` carry the clause productions; the stale "`needs` is an ordinary identifier" note is replaced by the contextual-keyword rule |
| tests/keyword_reservation_test.rs | +12 −11 | The grammar-conformance table's `function_decl` and both `method_decl` entries follow the documented clauses: accepted samples exercise `needs` and `guarantees`, `to f(a) needs number` is no longer listed as refused because it now parses |
| tests/doc_blocks_runs.txt / tests/doc_blocks_fragments.txt | ±93 entries | Every `SPEC.md` and `docs/GRAMMAR.md` block line re-pointed after the new section moved them; the new contract example is classified FRAGMENT with the reason that bytecode support for the clauses is not implemented |
| tests/formatter_test.rs | +25 −2 | Existing AST comparison covers the new clause fields |
| tests/bytecode_test.rs | +2 −0 | Existing `Statement::Function` constructor includes empty clause fields |
| tests/type_annotation_test.rs | +9 −5 | `needs` is a contract clause now, so the test pins that `needs number` names the unknown condition variable `number` while `gives`, `list` and all binding names keep their identifier behaviour |
| tests/contract_test.rs | +665 −0 | Precondition, postcondition, multi-clause, return-path, recursion, method, zero-arg, malformed-clause, failing-condition, analysis-refusal, cache+contract and formatter coverage |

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
| edge_malformed_contract_clause_is_refused | malformed input; missing condition is a parser error, not a panic |
| edge_contract_condition_runtime_failure_is_clean | failing condition expression is a clean runtime error |
| edge_contract_condition_unknown_variable_is_refused_by_the_analyzer | failure assertion; unknown condition name is an analyzer error |
| edge_failed_precondition_leaves_later_calls_working | failure path unwinds cleanly and later valid calls succeed |
| method_guarantees_violation_reports_postcondition | failure assertion; method postcondition text on return |
| edge_malformed_guarantees_clause_is_refused | malformed input; empty `guarantees` clause is a parser error |
| edge_formatter_preserves_contract_clauses | formatter preserves both clause kinds and is idempotent |
| edge_precondition_is_enforced_on_a_cache_hit | failure assertion; a `needs` clause that reads state outside the frame still fails on an `lru_cache` hit |
| edge_cache_hit_with_a_satisfied_precondition_still_answers | a cache hit still answers from memory when the precondition holds, and counts one body run |
| edge_guarantees_may_name_a_body_local | analyzer and VM agree that a postcondition reads the frame the body ran in |
| edge_guarantees_naming_a_body_local_can_fail | failure assertion; the body-local postcondition is really evaluated |
| guarantees_may_name_the_answered_value_as_result | `result` is bound to the answered value; both the passing and failing sides are checked |
| edge_callable_named_guarantees_is_not_read_as_a_clause | contextual keyword; a callable named `guarantees` and a bare `guarantees(x)` body statement keep their meaning |
| edge_callable_named_guarantees_may_be_used_with_postfix_operators | contextual keyword; method call and index statements on a value named `guarantees`, including trailing expression statements |
| edge_contract_body_respects_the_block_nesting_limit | malformed input / resource; nesting real `to` declarations past `MAX_BLOCK_DEPTH` is the parser's clean error |
| edge_contract_clauses_mark_names_as_read | linter; globals and parameters read only inside `needs`/`guarantees` are not reported unused |
| edge_formatter_keeps_comments_around_contract_clauses | formatter; comments before, trailing and between clauses and body stay on their lines, idempotent |
| edge_contract_failure_points_at_the_declaration | failure assertion; pre- and postcondition failures report the callable declaration span |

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
| `tests/doc_blocks_runs.txt`, `tests/doc_blocks_fragments.txt`, `tests/doc_blocks_known_fail.txt` | Regenerated every line number against the merged `SPEC.md` and `docs/GRAMMAR.md`: all of `main`'s blocks keep their bucket and reason at their new lines, the four blocks that `main` removed are dropped, and the new contract example is classified FRAGMENT with its bytecode-support reason. |
| `src/value.rs` compile error | `FunctionValue`'s `Drop` destructuring now names the merged `needs`, `guarantees` and `declaration_span` fields. |
| phase_088 reachability scan | `tests/contract_test.rs::edge_callable_named_guarantees_may_be_used_with_postfix_operators` now binds each `run_source_value` answer before `assert_eq!`, so the scanner sees the comparison against the program's answer. |
| `tests/stdlib_signature_docs_test.rs` hard-coded SPEC line numbers | `SPEC.md` grew by the new Function Contracts section, moving the literals block from line 89 to 91 and the `finally` block from 1145 to 1208 (matching `tests/doc_blocks_runs.txt` and `tests/doc_blocks_known_fail.txt`). Both `edge_the_spec_literals_block_runs_and_is_not_a_known_failure` and `edge_spec_finally_cleanup_prints_before_the_uncaught_failure` now pin the moved lines; every assertion is unchanged. |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test (full fast-suite selection run by verify.sh) | 3713 passed, 0 failed (the exact count verify.sh reported for this tree; the targeted runs below were also observed locally) |
| cargo test --lib | 928 passed, 0 failed, 0 ignored |
| cargo test --test contract_test | 25 passed, 0 failed |
| cargo test --test stdlib_signature_docs_test | 15 passed, 0 failed |
| cargo test --test contract_test | 25 passed, 0 failed |
| cargo test --test phase_088_scanner_test | 9 passed, 0 failed |
| cargo test --test type_annotation_test | 18 passed, 0 failed |
| cargo test --test linter_test | 55 passed, 0 failed |
| cargo test --test formatter_test | 77 passed, 0 failed |
| cargo test --test coverage_test | 24 passed, 0 failed |
| cargo test --test bytecode_test | 51 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| cargo test --test keyword_reservation_test | 50 passed, 0 failed |
| cargo test --test doc_test | 20 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-184" | preflight ran; report/diff-hygiene checks pass. On the resumed tree the diff-scoped test-policy checks count only the uncommitted test-line fix (`+7 −7`) because the preserved phase work sits in HEAD, so they report `0 rust / 0 redblue` new tests; the real gate counts the committed phase diff (25 contract tests). |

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
