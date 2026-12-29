# Phase 211 — Async/Await Structured Concurrency, Channels & Copy-on-Write List Semantics

## What changed
| File | Lines | What |
|---|---|---|
| `src/parser.rs` | +126 −18 | Parse contextual `async to` declarations and `spawn`/`await` expression prefixes while keeping the words ordinary identifiers elsewhere; add `Statement::AsyncFunction`, `Expr::Spawn` and `Expr::Await` with call-shape and worded-index-aware lookahead guards; allow `lru_cache(n) async to ...` decorators so the async cache path is reachable. |
| `src/interpreter.rs` | +176 −3 | Execute async declarations as task-starting callables, spawn named calls as fiber tasks, await task handles with clean errors for non-handles and finished tasks (including tasks that yield before returning and tasks that spawn/await children), propagate task failures through `await`, and reject unsupported async contracts with the same parser diagnostic as codegen. |
| `src/bytecode/codegen.rs` | +90 −7 | Compile `async to` declarations, `spawn` calls (including module-qualified method spawns), and `await` expressions into the existing bytecode call surface (`ASYNC_DECLARE`, `SPAWN_CALL`, `SPAWN_METHOD_CALL`, `AWAIT_TASK`); named spawn passes the target name so the VM resolves it with the walker's diagnostics, and unreachable misuse arms report `Error::Parser` with the parser's wording so a compile-time shape rejection is never misclassified as a runtime error. |
| `src/bytecode/vm.rs` | +183 −6 | Implement matching async task creation, spawn, await, handle validation, undeclared/builtin target diagnostics, re-resume after yield, nested task spawn/await, and failure propagation in the bytecode VM; module/object method dispatch reaches the async-aware call boundary and higher-order/direct callback paths do too so both engines agree. |
| `src/analyzer.rs` | +46 −2 | Treat `AsyncFunction` as a named callable in scoping, effect analysis and program metadata; analyze `Spawn`/`Await` operands; reject contracts on `async to` declarations so analyzer, walker and bytecode compiler agree. |
| `src/formatter.rs` | +29 −1 | Format async declarations and `spawn`/`await` expressions with correct precedence. |
| `src/fiber.rs` | +18 | Add shared error-message helpers for await/spawn misuse and awaiting an already-finished task. |
| `src/value.rs` | +23 | Add a shared `async_flag` to `FunctionValue` so `ASYNC_DECLARE` can mark a function async across clones without changing the bytecode format; list copy-on-write storage is unchanged from baseline. |
| `src/linter.rs`, `src/bundle.rs`, `src/doc.rs`, `src/stdlib.rs` | +31 | Register the new statement/expression forms in linting, bundling, documentation and internal stdlib call constants. |
| `src/repl/introspect.rs`, `src/repl/weight.rs`, `src/testing/coverage.rs` | +10 | Account for async declarations/expressions in REPL introspection, memory-weight accounting and coverage. |
| `SPEC.md`, `docs/GRAMMAR.md` | +41 −33 | Document `async to`, `spawn`, `await` and channels, while keeping the legacy `wait`/`parallel ... until done` forms marked not implemented. |
| `tests/phase_211_async_test.rs` | +411 | Integration tests covering both engines, task failures, channels, identifier compatibility, callable `spawn`/`await` function names, worded-index and module-qualified spawn forms, module-qualified async calls returning task handles, async callbacks, await/spawn misuse (including undeclared/builtin targets and parser-rejected non-name method spawn), task yield/resume, nested child spawn/await, async `lru_cache` memoisation, rejected async contracts, and copy-on-write list append aliasing semantics. |
| `tests/keyword_reservation_test.rs`, `tests/doc_blocks_*` | +53 −20 | Update keyword/conformance expectations and documentation-block classification for the newly implemented async forms. |

## Tests added
| Test | Edge class covered |
|---|---|
| `async_declaration_and_await_run_on_both_engines` | Happy path: `async to`, `spawn` and `await` agree on interpreter and bytecode VM |
| `edge_await_requires_a_live_task_handle` | Asserts failure: awaiting a non-handle is a clean runtime error naming the requirement |
| `edge_spawn_requires_a_function` | Asserts failure: spawning a non-function is a clean runtime error naming the requirement |
| `edge_spawn_of_undeclared_name_matches_on_both_engines` | Asserts failure: spawning an undeclared name gives identical diagnostics on both engines |
| `edge_spawn_of_builtin_matches_on_both_engines` | Asserts failure: spawning a builtin reports the builtin value identically on both engines |
| `edge_spawn_of_non_named_method_call_is_rejected_before_execution` | Asserts failure: `spawn get_record().value(1)` is rejected in the parser so both engines fail at the same stage |
| `edge_await_resumes_a_task_that_yields_before_returning` | Task suspension boundary: `await` re-resumes a task that calls `fiber.yield` before returning, discarding the yielded value |
| `edge_await_inside_task_spawns_and_awaits_child` | Nesting: an async task spawns and awaits a child task from inside its body |
| `async_task_failure_propagates_to_await` | Asserts failure: division-by-zero inside a task propagates through `await` on both engines |
| `async_tasks_interoperate_with_channels` | Task/channel interplay with a bounded channel and returned result |
| `async_consumer_receives_messages_sent_before_await` | Channel buffering and receive ordering across producer/consumer task handoff |
| `edge_await_finished_task_is_refused` | Asserts failure: awaiting an already-finished task is refused with a clear message |
| `edge_async_words_remain_ordinary_identifiers` | Contextual keyword boundary: `async`, `spawn`, `await` still work as variable names |
| `copy_on_write_append_grows_a_list_in_a_tight_loop_without_aliasing` | Copy-on-write aliasing: 200 appends grow the bound list without mutating an alias |
| `edge_async_task_preserves_argument_order_and_arithmetic` | Boundary: spawn forwards multiple arguments in order and returns the arithmetic result on both engines |
| `edge_channel_capacity_of_one_accepts_a_single_message` | Singleton boundary: a capacity-one channel buffers exactly one message before receive |
| `edge_await_nothing_is_refused` | Asserts failure: awaiting `nothing` is a clean runtime error naming the task-handle requirement |
| `edge_copy_on_write_append_starts_from_existing_items` | Copy-on-write boundary: append extends a pre-populated list from its existing length while preserving alias semantics |
| `edge_spawn_and_await_words_still_index_with_at` | Contextual-keyword boundary: `spawn at 0` and `await at 1` remain worded indexing on ordinary identifiers |
| `module_qualified_spawn_runs_on_both_engines` | Module-qualified `spawn Worker.twice(21)` resolves and runs identically on both engines |
| `edge_async_function_passed_to_map_returns_task_handles` | Async-aware higher-order callback: `map` over an `async to` function returns task handles on both engines |
| `edge_spawn_and_await_words_remain_callable_functions` | Contextual-keyword boundary: user functions named `spawn` and `await` remain callable on both engines |
| `module_qualified_async_function_call_returns_task_handle` | Module dispatch: `Worker.twice(21)` on an `async to` module function returns an awaitable handle on both engines |
| `edge_async_function_with_lru_cache_memoises_on_both_engines` | Cache branch: `lru_cache(10) async to` memoises repeated spawns on both engines |
| `edge_async_function_contracts_are_rejected_by_both_engines` | Asserts failure: contracts on `async to` are rejected consistently by analyzer, walker and bytecode compiler |
| `edge_await_bounds_a_task_that_never_stops_yielding` | Resource boundary: a task repeatedly yielding is bounded and refused on both engines |
| `edge_async_recursion_reports_the_fiber_limit_on_both_engines` | Recursion boundary: async self-recursion reports the fiber limit identically |
| `edge_unawaited_spawned_task_does_not_run_or_error_at_exit` | Lifecycle boundary: an unawaited spawned task neither runs silently nor errors at exit |
| `edge_async_map_holds_sixteen_handles_and_refuses_a_seventeenth` | Collection boundary: async map callback handles stop at the sixteen-handle limit with a clean refusal |
| `edge_private_and_public_async_module_declarations_parse_and_format` | Module declaration boundary: private/public `async to` forms parse and format stably |
| `edge_channel_zero_capacity_is_refused` | Asserts failure: `new channel(0)` is refused with the documented capacity error on both engines |
| `edge_channel_capacity_above_maximum_is_refused` | Asserts failure: a channel above the maximum capacity is refused on both engines |
| `edge_async_task_carries_nested_record_through_channel` | Nested payload boundary: a record containing a list crosses a bounded channel from a spawned task |

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --lib` | 1130 passed, 0 failed |
| `cargo test --test phase_211_async_test` | 33 passed, 0 failed |
| `cargo test --test keyword_reservation_test` | 50 passed, 0 failed |
| `cargo test --test doc_blocks_test` | 30 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-211"` | PREFLIGHT CLEAN (all diff/report/test-policy checks passed; report-honesty prints the documented under-claimed warning against the earlier 1993-test fast-suite run) |

## Invariants touched
- `async`, `spawn` and `await` are contextual keywords rather than newly reserved lexer keywords, so programs using them as ordinary identifiers continue to parse and run.
- `SPEC.md` and `docs/GRAMMAR.md` now document the implemented async forms; the legacy `wait` and `parallel ... until done` forms remain explicitly not implemented.
- No existing `Value` variants, error variants, `.rb` source extension or statement terminators changed.

## Known gaps / follow-ups
- In-place mutable buffer/list growth is out of this phase's delivered scope: list append already uses the baseline copy-on-write/Perceus storage, so the two append tests pin copy-on-write aliasing only, no execution-speed claim is made, and `docs/PERFORMANCE_HISTORY.md` is not touched.
- The legacy `wait` and `parallel ... until done` forms remain unimplemented and are documented as such.
- Function contracts (`needs`/`guarantees`) on `async to` declarations are not yet supported; the analyzer, walker and bytecode compiler all reject them with the same message.
- Non-blocking event-loop integration for network/timer operations continues to use the existing scheduler/reactor primitives; no new network primitive was added in this phase.
