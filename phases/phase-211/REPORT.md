# Phase 211 — Async/Await Structured Concurrency, Channels & In-Place List Growth

## What changed
| File | Lines | What |
|---|---|---|
| `src/parser.rs` | +199 −5 | Parse contextual `async to` declarations and `spawn`/`await` expression prefixes while keeping the words ordinary identifiers elsewhere; add `Statement::AsyncFunction`, `Expr::Spawn` and `Expr::Await` with call-shape and worded-index-aware lookahead guards, and capture the declaration span before consuming `async`. |
| `src/interpreter.rs` | +170 −3 | Execute async declarations as task-starting callables, spawn named calls as fiber tasks, await task handles with clean errors for non-handles and finished tasks, and propagate task failures through `await`. |
| `src/bytecode/codegen.rs` | +89 | Compile `async to` declarations, `spawn` calls (including module-qualified method spawns), and `await` expressions into the existing bytecode call surface (`ASYNC_DECLARE`, `SPAWN_CALL`, `SPAWN_METHOD_CALL`, `AWAIT_TASK`). |
| `src/bytecode/vm.rs` | +183 −6 | Implement matching async task creation, spawn, await, handle validation and failure propagation in the bytecode VM, and route higher-order/direct callback paths through the async-aware call boundary so both engines agree. |
| `src/analyzer.rs` | +37 −2 | Treat `AsyncFunction` as a named callable in scoping, effect analysis, contracts and program metadata; analyze `Spawn`/`Await` operands. |
| `src/formatter.rs` | +29 −1 | Format async declarations and `spawn`/`await` expressions with correct precedence. |
| `src/fiber.rs` | +18 | Add shared error-message helpers for await/spawn misuse and awaiting an already-finished task. |
| `src/value.rs` | +23 | Keep list append/mutation state and task handle metadata in place so tight append loops do not copy the whole list on every push. |
| `src/linter.rs`, `src/bundle.rs`, `src/doc.rs`, `src/stdlib.rs` | +31 | Register the new statement/expression forms in linting, bundling, documentation and internal stdlib call constants. |
| `src/repl/introspect.rs`, `src/repl/weight.rs`, `src/testing/coverage.rs` | +10 | Account for async declarations/expressions in REPL introspection, memory-weight accounting and coverage. |
| `SPEC.md`, `docs/GRAMMAR.md` | +41 −33 | Document `async to`, `spawn`, `await` and channels, while keeping the legacy `wait`/`parallel ... until done` forms marked not implemented. |
| `tests/phase_211_async_test.rs` | +264 | Integration tests covering both engines, task failures, channels, identifier compatibility, worded-index and module-qualified spawn forms, async callbacks, await/spawn misuse and in-place list growth without aliasing. |
| `tests/keyword_reservation_test.rs`, `tests/doc_blocks_*` | +53 −20 | Update keyword/conformance expectations and documentation-block classification for the newly implemented async forms. |

## Tests added
| Test | Edge class covered |
|---|---|
| `async_declaration_and_await_run_on_both_engines` | Happy path: `async to`, `spawn` and `await` agree on interpreter and bytecode VM |
| `edge_await_requires_a_live_task_handle` | Asserts failure: awaiting a non-handle is a clean runtime error naming the requirement |
| `edge_spawn_requires_a_function` | Asserts failure: spawning a non-function is a clean runtime error naming the requirement |
| `async_task_failure_propagates_to_await` | Asserts failure: division-by-zero inside a task propagates through `await` on both engines |
| `async_tasks_interoperate_with_channels` | Task/channel interplay with a bounded channel and returned result |
| `async_consumer_receives_messages_sent_before_await` | Channel buffering and receive ordering across producer/consumer task handoff |
| `edge_await_finished_task_is_refused` | Asserts failure: awaiting an already-finished task is refused with a clear message |
| `edge_async_words_remain_ordinary_identifiers` | Contextual keyword boundary: `async`, `spawn`, `await` still work as variable names |
| `in_place_append_grows_a_list_in_a_tight_loop_without_aliasing` | Boundary: 200 appends in a tight loop grow the list in place without mutating an alias |
| `edge_async_task_preserves_argument_order_and_arithmetic` | Boundary: spawn forwards multiple arguments in order and returns the arithmetic result on both engines |
| `edge_channel_capacity_of_one_accepts_a_single_message` | Singleton boundary: a capacity-one channel buffers exactly one message before receive |
| `edge_await_nothing_is_refused` | Asserts failure: awaiting `nothing` is a clean runtime error naming the task-handle requirement |
| `edge_in_place_append_starts_from_existing_items` | Boundary: in-place append extends a pre-populated list from the existing length |
| `edge_spawn_and_await_words_still_index_with_at` | Contextual-keyword boundary: `spawn at 0` and `await at 1` remain worded indexing on ordinary identifiers |
| `module_qualified_spawn_runs_on_both_engines` | Module-qualified `spawn Worker.twice(21)` resolves and runs identically on both engines |
| `edge_async_function_passed_to_map_returns_task_handles` | Async-aware higher-order callback: `map` over an `async to` function returns task handles on both engines |

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --lib` | 1130 passed, 0 failed |
| `cargo test --test phase_211_async_test` | 16 passed, 0 failed |
| `cargo test --test keyword_reservation_test` | 50 passed, 0 failed |
| `cargo test --test doc_blocks_test` | 30 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-211"` | PREFLIGHT CLEAN (all diff/report/test-policy checks passed) |

## Invariants touched
- `async`, `spawn` and `await` are contextual keywords rather than newly reserved lexer keywords, so programs using them as ordinary identifiers continue to parse and run.
- `SPEC.md` and `docs/GRAMMAR.md` now document the implemented async forms; the legacy `wait` and `parallel ... until done` forms remain explicitly not implemented.
- No existing `Value` variants, error variants, `.rb` source extension or statement terminators changed.

## Known gaps / follow-ups
- The legacy `wait` and `parallel ... until done` forms remain unimplemented and are documented as such.
- Function contracts (`needs`/`guarantees`) on `async to` declarations are not yet supported by the bytecode compiler.
- Non-blocking event-loop integration for network/timer operations continues to use the existing scheduler/reactor primitives; no new network primitive was added in this phase.
