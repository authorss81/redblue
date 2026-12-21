# Phase 181 — Block-scoped deterministic cleanup with `using ... as ... then ... end`

## What changed

| File | Lines | What |
|---|---|---|
| `src/parser.rs` | +162 −2 | `Statement::Using`, contextual `using_statement_ahead` (including the missing-`as` `using <expr> <name> then` shape), `parse_using`, and explicit missing-`as`/`then`/`end` diagnostics naming the offending token or end of input; `as` is required on the resource line, matching both recognizers |
| `src/analyzer.rs` | +19 −2 | Resource expression analyzed in the enclosing scope, resource name declared in a body-only scope, nested imports and scopes handled |
| `src/interpreter.rs` | +61 −0 | Tree-walker execution of `Statement::Using`: bind resource in its own scope, run body, hold loop/return signals, call `close`, restore pending unwind or replace it with the close failure, truncate scope |
| `src/bytecode/codegen.rs` | +88 −1 | Byte-compiles `using` as two `MATCH` binding scopes (a private resource snapshot and the body binding) plus a `TRY` whose synthetic `FinallyBody` loads the snapshot, closes both scopes, and then calls the internal close helper; closing both scopes before the fallible call keeps scope state clean even when close fails, and cleanup is not charged a step |
| `src/bytecode/vm.rs` | +47 −7 | Handles the internal `USING_CLOSE` call for the bytecode cleanup frame, dispatching the resource's `close` function (or callable builtin); also stops the `END_TRY_MARKER` success path from advancing a frame that an enclosing handler already resumed after a `finally` failure |
| `src/runtime.rs` | +16 −0 | `resource_close`: shared resource-property lookup and refusal for a missing or non-callable `close` field; documents that an `object` method named `close` is outside the field protocol |
| `src/stdlib.rs` | +5 −0 | Internal NUL-prefixed `USING_CLOSE` call name, kept out of `BUILTIN_NAMES` |
| `src/formatter.rs` | +14 −0 | Formats `using <resource> as <name> then ... end` |
| `src/linter.rs` | +14 −0 | Lints the resource expression and body with the resource binding scoped to the body; the scope is popped by `analyze_body_in_current_scope` when the body ends |
| `src/bundle.rs` | +6 −0 | Bundler walks `using` resource expressions and bodies |
| `src/repl/introspect.rs` | +5 −0 | AST statement kind and call-walk handling for `Using` |
| `src/repl/weight.rs` | +9 −0 | Weight/introspection walk descends into resource and body |
| `src/testing/coverage.rs` | +4 −0 | Coverage walk covers `using` bodies |
| `tests/phase_181_using_test.rs` | +600 −0 | 24 tests exercising both engines and asserting agreement, plus formatter, bundler, coverage, and REPL introspection/weight coverage |

The bytecode cleanup reuses existing `TRY`/`FinallyBody` and `MATCH` machinery, so no opcode, block kind or `.rbc` format change was needed. Both engines evaluate the resource once and close that snapshot (even if the body reassigns the `as` name), bind its name only for the block, and run `close` on normal exit, early `give back`, loop exit, and runtime failure. The cleanup loads the snapshot, pops both `MATCH` scopes with `END_MATCH` instructions, and only then calls the fallible internal close helper, so a failing close cannot skip the pops. Nested blocks close in LIFO order; a failing close replaces whatever was unwinding.

## Tests added

| Test | Edge class covered |
|---|---|
| `using_closes_the_resource_when_the_block_finishes_normally` | empty body and singleton/normal close; resource bound and closed once |
| `using_closes_the_resource_before_an_early_give_back` | early `give back`: close runs before the return completes, later statements do not run |
| `using_closes_the_resource_when_the_body_fails` | runtime failure in body: close runs before an enclosing `catch` handles the failure |
| `using_closes_the_resource_when_a_loop_exits_early` | loop exit via `break`, plus per-turn close on normal loop iterations |
| `edge_nested_using_blocks_close_in_lifo_order` | nesting: nested blocks close inner-then-outer on both normal completion and failure unwind |
| `edge_close_failure_replaces_the_unwinding_failure` | close failure replaces a different runtime failure from the body; caught message is the close's |
| `edge_close_failure_on_normal_exit_is_propagated` | close failure on normal exit is returned as a `RuntimeError` and stops later statements |
| `edge_close_failure_replaces_an_early_give_back` | close failure replaces an early `give back` return value |
| `edge_using_refuses_a_resource_without_a_callable_close` | type mismatch / missing field / non-record: missing `close`, non-callable `close`, and `nothing` fail cleanly and identically on both engines |
| `edge_using_missing_as_is_a_parser_error_naming_the_keyword` | malformed input: missing `as` is reachable through the `using <expr> <name> then` recognizer and produces a `ParserError` naming both `as` and the offending token |
| `edge_using_missing_then_is_a_parser_error_naming_the_token` | malformed input: missing `then` is a `ParserError` naming both `then` and the offending token |
| `edge_using_missing_end_is_a_parser_error_naming_the_keyword` | malformed input: missing `end` is a `ParserError` naming `end` and end of input |
| `using_resource_name_is_scoped_to_the_body` | scope/resource: reading the resource name after `end` is an `AnalyzerError` naming it |
| `using_closes_the_original_resource_when_the_body_reassigns_the_name` | reassigning the `as` binding to another resource, `nothing`, or `{close: 5}` still closes the evaluated resource on both engines |
| `edge_using_scope_does_not_leak_after_abrupt_exits` | scope cleanup after break, skip, caught failure, and repeated loop turns; reuse of the same name reads the new binding |
| `edge_using_newline_before_as_is_not_a_using_statement` | malformed input: a newline before `as` is a `ParserError`, matching the recognizers' same-line rule |
| `using_accepts_a_newline_between_the_name_and_then` | boundary: newline between the name and `then` is accepted and closes normally |
| `using_resource_binding_does_not_leak_into_following_statements` (linter) | scope pop verified: the resource binding does not shadow a later loop variable |
| `using_formats_idempotently_and_round_trips_nested_and_expression_resources` | formatter arm: nested `using` with call and record-literal resources formats idempotently, re-parses, and runs |
| `using_is_walked_by_the_bundler` | bundle arms: a `module` inside `using` is recorded and an import inside the block is inlined and runs |
| `using_coverage_measures_the_block_body` | coverage arm: the using body's statements are executable and reported covered |
| `using_repl_introspection_and_weight_walk_the_block` | REPL arms: `using` statement keyword, resource/body calls in source order, and weight of the binding plus expressions |
| `edge_close_failure_in_loop_reuses_the_resource_name` | resource/state: a failing close caught repeatedly in a loop leaves no stale resource scope and the name can be rebound |
| `edge_builtin_close_is_dispatched_identically_on_both_engines` | type/boundary: a zero-arg builtin close succeeds and an arity-mismatched builtin close fails identically on both engines |
| `edge_using_object_method_close_is_outside_the_field_protocol` | type mismatch: an object's `to can close()` method is refused because only a `close` field is part of the protocol |

### Mandatory edge-case matrix

- **empty / zero / nothing** — covered: empty `using` body in `using_closes_the_resource_when_the_block_finishes_normally`; `using nothing` is refused in `edge_using_refuses_a_resource_without_a_callable_close`.
- **singleton and boundary** — covered: six non-empty blocks in the tests exercise one resource, one early return, and one loop-exit boundary; `edge_nested_using_blocks_close_in_lifo_order` checks a two-deep nesting boundary.
- **out_of_bounds** — covered by the body's list index `values at 5` in `edge_close_failure_replaces_the_unwinding_failure`; the out-of-bounds failure is pushed through `using` cleanup and replaced by the failing close. The feature itself adds no indexing.
- **type mismatch** — covered: `{close: 5}` and `using nothing` are refused with a clean `RuntimeError` on both engines in `edge_using_refuses_a_resource_without_a_callable_close`.
- **type coercion boundaries** — covered: the numeric boundary `1 / 0` is used as both body failure and close failure fixtures, asserting the exact `Division by zero` runtime error; no numeric coercion is added by `using`.
- **unicode and escapes** — N/A: `using` adds no text parsing, escaping, or output encoding; resource names follow the existing identifier token rules and text emitted by `close` passes through the existing string path unchanged.
- **nesting and recursion** — covered: two nested `using` blocks close LIFO on normal and failing exits; functions returning from inside `using` exercise call-frame unwinding; recursion adds no new frame type and uses existing call-depth limits.
- **duplicate and missing keys** — covered: missing `close` in `{label: "no close"}` is refused cleanly; no duplicate assignment or record construction is added by the statement itself.
- **malformed input** — covered: missing `as`, `then` and `end` produce explicit `ParserError`s naming the keyword and offending token or end of input; both engines run the same parser and agree.
- **resource and state** — covered: `close` runs on normal exit, early `give back`, loop `break`, runtime failure, and closes nested resources in LIFO order; the `close` failure replaces the pending unwind. The block-scope binding is verified unreadable after `end`.

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 886 passed, 0 failed, 0 ignored |
| cargo test --test phase_181_using_test | 24 passed, 0 failed, 0 ignored |
| cargo test --test linter_test | 54 passed, 0 failed, 0 ignored |
| cargo test --test formatter_test --test linter_test --test tooling_grammar_test --test bytecode_docs_test --test keyword_reservation_test --test parser_hardening_test | pass |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-181" | pass — `PREFLIGHT CLEAN — phase-181` (diff-based checks; preflight skipped cargo fmt and examples because it does not build; fmt, clippy, lib and targeted suites were run separately above) |

## Invariants touched

- None of the language invariants changed: `.rb`/`.rbl` extension, `end`-terminated blocks, `set x to <expr>`, `say`, `Value` variants, `Error` variants, trailing-comma/interpolation syntax, and existing tests/examples/modules all remain untouched.
- Adding contextual `using` as a statement preserves `using` as an ordinary identifier outside the `using <expr> as <name>` shape.
- `.rbc` bytecode format version 8 is unchanged; cleanup uses existing `MATCH`, `TRY`, `FinallyBody`, and internal call machinery.

## Known gaps / follow-ups

- None within phase scope. The resource protocol is a `close` field holding a zero-argument function (or builtin) on a record or an `object` value's fields; an `object` method named `close` is intentionally outside the protocol and is documented in `runtime::resource_close`, with a test pinning the refusal. Richer resource types can build on this protocol in later phases.
