# Phase 183 — Expose Native Language `channel`, `send` & `receive` Syntax

## Evidence reproduced
- `docs/FUTURE_ROADMAP_AND_DEFERRED.md:731-744` specifies the native channel surface:
  `set jobs to new channel`, `send item to jobs`, and `set work to receive from jobs`.
- Before implementation, `target/debug/rb run target/tmp/phase183_repro.rb` rejected `say receive from c` with:
  `Error: ParserError: Unexpected token 'from'` at line 3, column 13.
- The first red test was `cargo test --test phase_183_channel_syntax_test native_channel_send_and_receive_syntax_runs_on_both_engines`, which failed with:
  `walker failed: Parser("Unexpected token 'from'", Span { line: 5, column: 13, end_line: 5, end_column: 17 })`.
- Contextual parsing was used for `new channel`, `send`, and `receive from` so `new`, `send`, `receive`, and `channel` remain usable identifiers where they are not in a channel-syntax position, preserving keyword reservation and existing programs. `from` is not an ordinary identifier: it already lexes to the reserved `TokenKind::From` keyword (`src/lexer.rs`), and the new `receive from` syntax reuses that existing token.

## What changed
| File | Lines | What |
|---|---|---|
| src/parser.rs | +216 | Adds `Expr::ChannelCreate`, `Expr::ChannelReceive`, and `Statement::Send`; contextual parser arms for `new channel[(capacity)]`, `send <value> to <channel>`, and `receive from <channel>`; `new channel()` is rejected with a spanned parser error rather than silently becoming an unbounded channel, matching the rejection of `new channel(0)`; lookahead speculatively parses the value in place over a saved cursor (no token-stream clones, so large files stay linear) and treats a statement as native send only when the value is followed by top-level `to`, so `(1 + 1) * 2`, `(xs)[0]`, and `(c).field` stay native sends while `send + 1`, `send.foo()`, `send[0]`, and `send(...)` stay ordinary expressions; `send to ...` is routed explicitly to `parse_send` so the missing-value diagnostic is always produced; nesting guards release on every early error path in `parse_send`, `parse_new_channel`, and `parse_channel_receive`; malformed capacity lists fall through to the `)` expectation; spans and `describe_expr` support. |
| src/interpreter.rs | +47 | Evaluates the new AST nodes on the tree-walking engine through the shared `channel` runtime primitives, evaluates `send <value> to <channel>` value-then-channel in written order, aligns `send`/`receive` blocking and closed-channel `RuntimeError` behaviour, and refuses native channel syntax under profiles that withhold the `channel` module after evaluating operands in the same order as the bytecode engine. |
| src/bytecode/codegen.rs | +33 | Compiles the new AST nodes to `CALL_METHOD` on the internal `$channel` receiver, which cannot be spelled as an identifier and therefore cannot be shadowed by a program-declared `channel` module; `send` emits value then channel in source order. |
| src/bytecode/vm.rs | +18 | Resolves the internal native-channel receiver directly to `call_channel_module`, restores handle-then-value order for `$channel.send`, and applies the same profile check as the tree-walking engine. |
| src/channel.rs | +6 | Adds the internal `NATIVE_SYNTAX_RECEIVER` marker constant used by codegen and the bytecode VM. |
| src/analyzer.rs | +14 | Walks `send` operands and channel expressions for unknown-name and scope analysis; includes `send` in import/name scans. |
| src/linter.rs | +10 | Treats `send` values/channels and channel expressions as variable uses so the unused-variable lint remains accurate. |
| src/formatter.rs | +19 | Formats `send ... to ...`, `new channel[(capacity)]`, and `receive from ...` with precedence handling. |
| src/repl/introspect.rs | +11 | Includes the new statement/expression forms in call-discovery walks. |
| src/repl/weight.rs | +12 | Includes the new statement/expression forms in expression-weight accounting. |
| tests/phase_183_channel_syntax_test.rs | +579 | Cross-engine integration tests for native channel syntax, ordering, fibers, closed-channel failure, invalid handles/capacities, parse errors (including empty capacity parentheses, trailing capacity commas, and `send to`), identifier coexistence, module-shadowing independence, parenthesized send value forms, statement-initial ordinary `send` expressions, call-vs-syntax disambiguation, positive capacity/postfix operands, explicit value-then-channel operand side-effect order, a function ending in `send` returning `nothing` on both engines, Core-profile refusal with operand side-effect parity, and formatter round-tripping. |
| phases/phase-183/REPORT.md | +~80 | This report. |

## Tests added
| Test | Edge class covered |
|---|---|
| `native_channel_send_and_receive_syntax_runs_on_both_engines` | Happy path: `new channel`, `send ... to`, `receive from` transfer text and parenthesized expression values identically on both engines. |
| `edge_native_channel_syntax_is_independent_of_declared_channel_module` | Nesting/name shadowing: a program-declared `channel` module still shadows explicit `channel.create()`, while native channel syntax continues to reach the channel primitive on both engines. |
| `edge_native_channel_send_evaluates_value_before_channel` | Evaluation order: `send <value> to <channel>` runs operand side effects value-then-channel and both engines produce the exact `value`, `channel`, `payload` trace. |
| `edge_native_channel_buffered_send_receive_order` | Ordering/boundary: buffered sends deliver messages in FIFO send order with deterministic output on both engines. |
| `edge_native_channel_transfers_across_parallel_fibers_on_both_engines` | Concurrency/nesting: native sends and receives transfer three messages between producer and consumer fibers through the existing `parallel.run` machinery. |
| `edge_native_channel_closed_empty_receive_fails_cleanly` | Failure assertion/resource: receiving from a closed empty channel is a clean `RuntimeError` mentioning `closed` with identical messages on both engines. |
| `edge_native_channel_syntax_errors_are_refused` | Malformed input: missing `to`, missing value after `send` (including `send to`), missing channel after `receive from`, extra capacity arguments, a trailing capacity comma, and empty capacity parentheses `new channel()` are parser errors mentioning the expected token. |
| `edge_native_channel_rejects_invalid_handles_and_capacities` | Type mismatch/out-of-bounds: sending to a non-handle, receiving from `nothing`, and creating capacity-zero channels fail cleanly with matching errors on both engines. |
| `edge_native_channel_words_remain_ordinary_identifiers` | Identifier compatibility: `send`, `receive`, `new`, and `channel` still work as ordinary variable names when not in channel syntax positions. |
| `edge_send_parenthesized_value_prefix_forms_are_native_send` | Deep nesting/operator and postfix tails after a parenthesized send value: `(1 + 1) * 2`, `(xs)[0]`, and `(rec).n` parse as native sends and match on both engines. |
| `edge_send_statement_initial_expression_forms_remain_ordinary` | Call-vs-syntax disambiguation: statement-initial `send + 1`, `send[0]`, and `send.foo()` remain ordinary expressions on both engines. |
| `edge_send_word_remains_a_callable_function` | Call-vs-syntax disambiguation: a user-defined `to send(x)` remains callable as `send(1)`, `send (1 + 1)`, and inside `send(1) is equal to 2`. |
| `edge_native_channel_positive_capacity_and_postfix_operands` | Boundary/positive capacity: `new channel(2)` and `new channel(1)` deliver buffered messages; `xs[0]` and `get()` work as send/receive channel operands. |
| `edge_native_channel_words_coexist_with_user_bindings` | Identifier compatibility: bindings named `send`, `receive`, `new`, and `channel` coexist with native channel syntax and `channel.create()` on both engines. |
| `edge_native_channel_syntax_is_refused_by_core_profile_on_both_engines` | Failure assertion/profile parity: all three forms (`new channel`, capacity creation, `send`, `receive`) are refused under `Core` with matching messages, and operand side effects (`say` in operand calls) match on both engines. |
| `edge_send_statement_final_function_value_is_nothing_on_both_engines` | Value-reading block boundary: a function whose final statement is `send x to c` returns `nothing` identically on both engines while delivering the sent value. |
| `edge_native_channel_syntax_formats_and_round_trips` | Formatter round-trip/idempotence: binary and unary `send` values, `new channel`, `new channel(2)`, nested `receive from receive from c`, and `receive from xs[0]` survive formatting with the same AST. |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test (full gate, all targets) | 5084 passed, 0 failed, 0 ignored |
| cargo test --lib | 1082 passed, 0 failed, 0 ignored |
| cargo test --test phase_183_channel_syntax_test | 17 passed, 0 failed, 0 ignored |
| cargo test --test phase_171_concurrency_test | 29 passed, 0 failed, 0 ignored |
| cargo test --test formatter_test | 77 passed, 0 failed, 0 ignored |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-183" | pass |

## Invariants touched
- No new reserved keywords were added to the lexer; `new`, `send`, `receive`, and `channel` remain contextual/ordinary identifiers outside their syntax positions. `from` was already the reserved `TokenKind::From` keyword.
- Existing `Value` variants and public `Error` variants are unchanged; channel failures continue through the existing `Error::Runtime`/`Limit` paths from `src/channel.rs`.
- Both engines share the existing `channel` runtime state and error messages, including closed-empty receive refusal and no-runnable-peer waits.
- Native channel syntax is refused by profiles that withhold the `channel` module; both engines evaluate the expression operands before that profile refusal, matching their existing module-call evaluation order.

## Known gaps / follow-ups
- Channel syntax supports channels created with an optional capacity; a separate `close` keyword is not added in this phase, so closing uses the existing `channel.close(handle)` call.
- `send <value> to <channel>` evaluates its value before its channel in both engines, matching the written source order; the bytecode VM reorders the internal `$channel.send` operands to the runtime primitive's handle-then-value convention.
