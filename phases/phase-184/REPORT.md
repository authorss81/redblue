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
| src/parser.rs | +170 −15 | `Statement::Function`/`Statement::Method` carry `needs` and `guarantees` clauses; `parse_callable` lifts leading `needs` and trailing `guarantees` out of the body; `describe_expr` renders a clause for diagnostics |
| src/value.rs | +28 −0 | `FunctionValue` stores the declaration's contract clauses (shared via `Arc`) with `with_contracts`, `needs` and `guarantees` accessors |
| src/interpreter.rs | +64 −14 | `make_function_with_contracts`; `call_user_function` checks `needs` before the body and `guarantees` after every successful exit path, raising `ContractError: precondition/postcondition of '<fn>' failed: <condition>` |
| src/analyzer.rs | +12 −4 | `needs`/`guarantees` expressions are analyzed in the callable's scope so parameters and captures resolve |
| src/formatter.rs | +52 −13 | Formats `needs`/`guarantees` clauses around a callable body |
| src/bytecode/codegen.rs | +14 −0 | Refuses contract clauses explicitly instead of silently dropping them (bytecode support is a follow-up) |
| tests/formatter_test.rs | +34 −6 | Existing AST comparison covers the new clause fields |
| tests/bytecode_test.rs | +2 −0 | Existing `Statement::Function` constructor includes empty clause fields |
| tests/contract_test.rs | +336 (new) | Precondition, postcondition, multi-clause, return-path, recursion, method, zero-arg, malformed-clause, failing-condition and formatter coverage |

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
| edge_formatter_preserves_contract_clauses | formatter preserves both clause kinds and is idempotent |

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

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 886 passed, 0 failed |
| cargo test --test contract_test | 11 passed, 0 failed |
| cargo test --test formatter_test | 77 passed, 0 failed |
| cargo test --test bytecode_test | 51 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-184" | pass (preflight clean; build gates skipped) |

## Invariants touched

- The `Value` variants and `Error::{Lexer,Parser,Analyzer,Runtime,Io}` public
  enum are unchanged; contract failures use `Error::Runtime` with a
  `ContractError:` message prefix.
- Existing `.rb` programs without contracts parse and behave identically; the
  `.rbc` bytecode format and existing bytecode output are unchanged.
- No existing test was weakened or skipped.

## Known gaps / follow-ups

- The bytecode compiler currently refuses programs containing `needs` or
  `guarantees` with a parser error instead of silently dropping the checks.
  Implementing the clauses in the bytecode VM would require a contract-check
  lowering path and is left as a follow-up outside this phase's interpreter
  scope.
- Function literals do not yet accept contract clauses; only named functions and
  methods do.
