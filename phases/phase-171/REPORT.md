# Phase 171 — Structured Concurrency Blocks & Safe Channels (`parallel`, `channel`)

## Evidence reproduced
- `docs/FUTURE_ROADMAP_AND_DEFERRED.md:477-493` requested structured `parallel ... until done` execution and thread-safe message channels.
- Existing keyword tests reserve `parallel`, `wait` and `done` as ordinary words (`tests/keyword_reservation_test.rs`, `tests/bootstrap_selfhost_test.rs`), so the primitives are exposed as the runtime modules `parallel` and `channel`, mirroring `fiber`.
- The first red test was `cargo test --test phase_171_concurrency_test channel_send_receive_and_close_semantics`, which failed before implementation with:
  `RuntimeError: Module 'channel' has no function 'create'`.
- Resumed gate failure reproduced with `cargo test --test stdlib_gap_survey_test edge_every_citation_resolves_to_a_line_that_exists`: `SURVEY.md` cited `src/stdlib.rs:2437` for `regex_builtin`, but the phase's `src/stdlib.rs` additions shifted `fn regex_builtin` to line 2444, so the citation landed on an empty line. The survey citation was re-anchored to `src/stdlib.rs:2444` and the test passes.

## What changed
| File | Lines | What |
|---|---|---|
| src/channel.rs | +814 | New runtime module `channel`: thread-safe `ChannelState` with `Mutex`/`Condvar` unbounded or bounded buffer, blocking `send` on a full bounded channel, `close` waking all parked senders/receivers, idempotent close, `receive` draining buffered items before reporting closed, and closed sends/receives returned as clean `Runtime` errors. Opaque channel handles are records carrying a hidden marker object resolved through a program-side `ChannelProgram` table shared by `Arc` across forks; copied handles resolve across parallel tasks and fibers, while plain records, forged markers, and handles from another program are refused, and the hidden handle field is filtered from `Value` record display so printing a handle stays opaque. Bounds: `MAX_CHANNELS = 256` per program, capacity `1..=MAX_CHANNEL_CAPACITY` (`1,048,576`), and `MAX_UNBOUNDED_CHANNEL_ITEMS = 16,384` for channels created without an explicit capacity (a send past it fails with `ChannelFailure::Limit`). Waits are scope-aware: a per-scope `CancelToken` (linked to parent scopes) plus a shared runnable-worker counter lets a failed sibling cancel and wake blocked senders/receivers, and refuses waits when no other task can make progress (`no other task is runnable`) with a bounded polling fallback for the handoff race. Unit tests cover blocking backpressure, close wakeups, drain-after-close, forged/foreign handles, capacity bounds, the channel cap, and the unbounded-buffer cap. |
| src/parallel.rs | +152 | New module defining the `parallel` runtime surface: `parallel.run` accepts a list of zero-argument functions, varargs of zero-argument functions, a single function, or an empty list, with a `MAX_PARALLEL_CHILDREN = 64` cap; non-functions and functions with parameters are refused with clean `Runtime` errors and over-cap scopes with `Limit`. Also provides `SharedStepBudget` (`Arc<AtomicUsize>`) and `charge_shared_step` so a parent and all concurrent children consume one CAS-protected step budget. Unit tests cover empty/non-function parsing and the child cap. |
| src/interpreter.rs | +228 −1 | Adds `channel_program: Arc<ChannelProgram>`, `shared_steps`, `cancel_token`, and `holds_runnable_slot` to `Vm`, initialized per program, shared by `fork()`, and therefore by parallel/fiber workers. Dispatches `channel.*` and `parallel.run` on the tree-walking engine. `run_parallel` forks one worker VM per child, runs each zero-argument function on its own thread with a fiber-sized stack, reserves runnable slots for children while releasing the joining parent's slot, links a scope cancellation token so a failing child wakes blocked channel waiters, joins every thread before returning, merges child output in argument order deterministically, charges every child against one shared CAS step budget (no per-child duplication), enforces the shared output limit, and applies explicit error precedence: earliest non-cancellation child error, then output limit, then cancellation error (spawn failures and child panics become clean `Runtime` errors). Also hides channel marker objects from object-type inspection alongside fiber markers, and makes scratch and fiber forks inherit the executing thread's runnable-slot ownership so a fiber or REPL probe VM calling `parallel.run` releases its own slot instead of leaving a stale runnable count. |
| src/bytecode/vm.rs | +231 | Adds the same shared `channel_program`, `shared_steps`, `cancel_token`, and `holds_runnable_slot` to `BytecodeVm`, copied by `fork_for_fiber`, dispatches `channel.*` and `parallel.run` on the bytecode engine, and runs each child on an isolated bytecode worker VM clone on its own OS thread. Joins all children, merges output in argument order, accounts every child against the same shared step budget, enforces the output limit, and applies the same error precedence as the tree-walking engine so both engines produce identical results and failures, and gives fiber/scratch forks the resumer's runnable-slot ownership for the same channel-wait semantics. |
| src/bytecode/jit.rs | +6 | `unsafe impl Send for ExecutableMemory` with a safety comment: the mapping is uniquely owned and thread-agnostic, which lets a freshly forked bytecode worker VM cross to a parallel thread. |
| src/stdlib.rs | +18 −5 | Recognizes `channel` and `parallel` alongside `fiber` as runtime-resolved modules in `profile_binds_module` and `profile_module_error`: bound by the `Full` profile, refused by `Core` with the standard profile message, and accepted by the analyzer as module receivers. |
| src/lib.rs | +2 | Registers `mod channel;` and `mod parallel;`. |
| src/value.rs | +1 | Filters the hidden `__channel_handle` bookkeeping field out of record display so `say c` renders a channel handle interactively without leaking internal fields. |
| src/repl/mod.rs | +7 −3 | Hides channel-handle marker objects from REPL shape listings alongside fiber markers. |
| tests/phase_171_concurrency_test.rs | +807 | Integration coverage for both engines: channel send/receive/close semantics, parallel join/result ordering, cross-task channel pipelines, bounded-channel backpressure, first-child error propagation after sibling completion, malformed input refusals, closed-send/idempotent-close/nested Unicode payloads, `Core`-profile refusal, shared step budget (including one child looping past it with a trivial sibling), shared output limit and runtime-error precedence over it, nested parallel scopes, declared-module shadowing, sibling error waking blocked channel waits, sibling exit without progress, lone-thread wait refusal, and unbounded buffer cap as a catchable `Limit`. |
| SURVEY.md | +1 −1 | Re-anchors the `regex_builtin` evidence citation from `src/stdlib.rs:2437` to `src/stdlib.rs:2444` after this phase's `src/stdlib.rs` additions shifted the function; fixes `edge_every_citation_resolves_to_a_line_that_exists`. |
| phases/phase-171/REPORT.md | +99 | This report. |

## Tests added
| Test | Edge class covered |
|---|---|
| `channel::tests::edge_bounded_channel_blocks_sender_until_receive_frees_a_slot` | Bounded-channel backpressure: a sender parks on a full capacity-one channel until a receive frees a slot |
| `channel::tests::edge_close_wakes_a_blocked_sender_with_closed_error` | Resource/closing: closing a full channel wakes a parked sender with a clean closed error |
| `channel::tests::edge_closed_channel_drains_buffered_items_before_reporting_closed` | Closed-channel drain order: buffered items are received, then an empty closed receive errors |
| `channel::tests::edge_forged_and_foreign_channel_handles_are_refused` | Type/malformed handle: plain records, wrong fields, numeric markers, unminted markers, and handles from another program are refused |
| `channel::tests::edge_channel_capacity_bounds_are_enforced` | Boundary/type: omitted capacity, capacity 1, maximum capacity; rejects 0, negative, fractional, NaN, infinity, over-max, text, and extra arguments |
| `channel::tests::edge_channel_program_caps_the_number_of_live_channels` | Resource limit: exactly `MAX_CHANNELS` channels succeed and the next fails with `Limit` |
| `channel::tests::edge_unbounded_channel_buffer_is_capped` | Resource limit: an omitted-capacity channel accepts exactly `MAX_UNBOUNDED_CHANNEL_ITEMS` sends and the next fails with `ChannelFailure::Limit` |
| `parallel::tests::edge_parallel_rejects_more_than_the_child_limit` | Resource limit: lists and varargs past `MAX_PARALLEL_CHILDREN` fail with `Limit` |
| `parallel::tests::edge_parallel_parses_empty_and_refuses_non_functions` | Empty input and type mismatch: empty list/no args are valid no-ops; non-functions and list elements that are not functions are refused |
| `channel_send_receive_and_close_semantics` | Integration: send/receive, close, drained closed receive error, both engines agree |
| `parallel_run_joins_children_and_aggregates_results_in_order` | Integration: list/varargs/single/empty scopes, deterministic output and result ordering, all children joined |
| `parallel_channel_pipeline_shares_handles_across_tasks` | Integration: channel handle created in parent resolves in concurrent producer/consumer children; Unicode payload |
| `edge_bounded_channel_backpressure_keeps_every_message` | Integration: capacity-one channel with a delayed consumer parks and resumes a three-message producer without loss, in both engines |
| `edge_first_child_error_propagates_after_siblings_finish` | Integration: first child error is catchable and reported only after the sibling runs; earlier argument-order child wins even when a later child fails sooner |
| `edge_channel_and_parallel_refuse_malformed_inputs` | Integration: invalid capacities, non-handle send, extra receive args, non-function task, parameterized task, unknown module members |
| `edge_channel_send_on_closed_is_idempotent_close_and_nested_values` | Integration: double close, send-on-closed refusal, nested record/list/Unicode/empty payload roundtrip |
| `edge_channel_and_parallel_are_refused_by_core_profile` | Integration: `Core` profile reports module withheld in both engines and matches `profile_module_error` |
| `edge_parallel_children_share_one_step_budget` | Integration: each child alone fits a 20-step budget but together exceed one CAS-shared counter; both engines report the same shared limit |
| `edge_parallel_output_limit_across_children_is_charged` | Integration: two children each under the limit overflow the parent's merged output limit |
| `edge_nested_parallel_scopes_join_inner_before_outer` | Integration: nested parallel scope joins inner children before outer returns |
| `edge_declared_channel_and_parallel_modules_take_precedence` | Integration: program-declared `channel` and `parallel` modules shadow runtime primitives |
| `edge_channel_receive_wakes_when_parallel_sender_sends` | Integration: receiving from an empty open channel blocks and wakes when a parallel sibling sends |
| `edge_channel_close_wakes_blocked_parallel_receiver_with_closed_error` | Integration failure assertion: closing an empty channel wakes a blocked parallel receiver with a clean closed error on both engines (`is_err()`) |
| `edge_channel_bounded_sender_wakes_on_close_with_closed_error` | Integration: closing a full capacity-one channel wakes a blocked parallel sender with a clean closed error |
| `edge_parallel_sibling_error_wakes_blocked_channel_waiters` | Integration: a sibling division-by-zero cancels both a blocked empty-channel receiver and a blocked full-channel sender, and the scope reports the real sibling error on both engines |
| `edge_inline_sibling_failure_wakes_blocked_channel_receiver` | Integration: the reviewer's inline `to()` sibling failure example wakes the blocked receiver with `Division by zero` |
| `edge_unbounded_channel_buffer_cap_is_a_catchable_limit_in_both_engines` | Integration: sending past the unbounded-channel item cap raises a `Limit` catchable by `catch error of Limit` on both engines |
| `edge_channel_wait_wakes_when_sibling_returns_without_sending` | Integration: a blocked receiver and a blocked bounded sender both fail cleanly with `no other task is runnable` when the only sibling returns without progress |
| `edge_main_thread_channel_wait_refuses_when_no_other_task_is_runnable` | Integration: a lone main thread refuses blocked receive on an empty channel and blocked send on a full bounded channel instead of hanging |
| `edge_parallel_child_looping_past_shared_budget_with_trivial_sibling` | Integration: one child looping 100,000 iterations with a trivial sibling exhausts a 50-step shared budget before completing, and both engines agree on the error and merged output |
| `edge_runtime_child_error_beats_sibling_output_limit` | Integration: a child's `Division by zero` wins over a noisy sibling overflowing the output limit |
| `edge_fiber_parallel_child_blocked_on_empty_channel_fails_cleanly` | Integration failure assertion: a fiber whose only parallel child blocks on an empty channel fails with `no other task is runnable` on both engines instead of hanging |
| `edge_fiber_inside_parallel_child_receives_from_sibling` | Integration: a fiber running inside a parallel child parks on a channel and wakes when a sibling child sends |
| `edge_channel_handle_display_is_opaque_and_deterministic` | Integration: `say` and `to_text` of a channel handle hide `__channel_handle` and print identically on both engines and across runs |
| `edge_forked_scratch_vm_parallel_child_blocked_fails_cleanly` | Integration failure assertion: a `Vm::fork()` scratch VM (REPL/probe path) releases its inherited runnable slot so a blocked parallel child fails instead of hanging |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test (full suite) | deferred to dispatcher full gate per workspace execution-speed rule (not run locally) |
| cargo test --lib | 1066 passed, 0 failed, 0 ignored |
| cargo test --test phase_171_concurrency_test | 26 passed, 0 failed, 0 ignored |
| cargo test --test phase_168_fiber_test | 30 passed, 0 failed, 0 ignored |
| cargo test --test typed_catch_test | 19 passed, 0 failed, 0 ignored |
| cargo test --test stdlib_gap_survey_test | 6 passed, 0 failed, 0 ignored |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-171" | PREFLIGHT CLEAN — manifest, report, diff hygiene, test policy pass; fmt/examples skipped by preflight |

## Invariants touched
- No lexer, parser, grammar, `Value` variant, or error enum changed. `parallel`, `wait`, and `done` remain ordinary identifiers; the feature is delivered through runtime-resolved modules `parallel` and `channel`, matching `fiber`'s precedent and preserving all existing keyword/self-host tests.
- `channel` and `parallel` are `Full`-profile modules; `Core` refuses them with the standard profile error.
- `parallel.run` is structured: it joins every child thread (including successful siblings when one fails, spawn errors, or panics) before returning or raising, and never returns while a child is still running. A failing child cancels its scope's `CancelToken`, releases its runnable slot, and wakes every parked channel waiter so blocked siblings return cleanly instead of deadlocking. Error precedence is deterministic across both engines: earliest non-cancellation child error, then shared output limit, then cancellation error.
- One step budget is shared by the parent and all parallel descendants through `Arc<AtomicUsize>` CAS charging; children cannot multiply the budget by each taking the full remaining allowance.
- Channel handles are opaque records backed by a shared side table; forged handles and handles from a different program are refused, and messages are transferred under a mutex-protected buffer with condition variables. Blocking waits release the worker's runnable slot and refuse with `no other task is runnable` when no peer can make progress (including a lone main thread), with a 100 ms grace window covering the notify-to-reacquire handoff race.
- `unsafe impl Send for ExecutableMemory` moves the owned mmap pointer across a freshly forked worker VM; it adds no `Sync` and the mapping is uniquely owned and thread-agnostic.

## Test matrix coverage
- **empty**: empty `parallel.run([])` and `parallel.run()` return `[]`; empty closed channel receive errors cleanly; empty nested list payload roundtrips.
- **singleton**: single-task `parallel.run(first)`, capacity-one channel, single channel message, one channel handle.
- **boundary**: capacity 1 and `MAX_CHANNEL_CAPACITY` accepted; `MAX_CHANNELS` exact cap; `MAX_PARALLEL_CHILDREN + 1` refused; result indexes `[0]`/`[1]` and nested `[2]`/length 3 asserted; step-budget threshold tested.
- **out_of_bounds**: capacity 0/negative/over-max rejected, channels past cap rejected, tasks past cap rejected, forged/non-handle/foreign handles rejected, unknown module members rejected.
- **type_mismatch**: text capacity, non-function values, lists containing non-functions, functions with parameters, non-handle record to send/receive, extra/missing arguments.
- **type_coercion/numeric boundaries**: NaN, infinity, fractional and negative capacity rejected; `1 / 0` in a child propagates as `Division by zero`; payloads preserve arbitrary `Value` types exactly with no coercion.
- **unicode/escapes**: `"héllo"` and `"世界"` payloads travel between parallel children and through nested channel records unchanged.
- **nesting/recursion**: nested record/list values roundtrip through channels; nested `parallel.run` scopes join inner children before the outer scope returns.
- **duplicate/missing keys**: idempotent double `channel.close`; forged record with marker field refused; unknown `channel.*`/`parallel.*` members refused.
- **malformed input**: invalid capacity forms, wrong arity, non-function tasks, parameterized tasks, non-handle sends, and closed-channel sends/receives produce clean errors with matching text on both engines.
- **resource/state**: channel count cap, capacity range cap, unbounded item cap, child count cap, shared output-byte limit, one shared step budget across all descendants, sibling-error cancellation of blocked waits, sibling-exit no-progress refusal, lone-thread wait refusal, blocked-sender wakeup on close, and child panic/spawn errors handled without leaving the scope early.

## Known gaps / follow-ups
- `parallel.run` executes zero-argument functions or closures; passing arguments to each child is written by closing over values or sending them through a channel. This matches the structured-scope contract and keeps the surface small.
- Parallel child global modifications are isolated (each child runs on a forked VM), while channels provide explicit cross-child communication; mutating a shared global from a child does not merge back into the parent.
- A channel wait is bounded only by scope cancellation and the no-other-runnable deadlock check; a program whose sibling stays runnable but never sends/closes can still wait indefinitely. There is no wall-clock channel timeout API in this phase, and channels created without an explicit capacity are capped at `MAX_UNBOUNDED_CHANNEL_ITEMS` (16,384) buffered items rather than truly unbounded.
- `parallel.run` uses one OS thread per child up to `MAX_PARALLEL_CHILDREN`; integrating it with the phase-169 work-stealing scheduler and phase-170 reactor event loop is a follow-up.
- The added `Send` impl in `src/bytecode/jit.rs` is exercised by moving forked bytecode worker VMs to parallel threads; cross-platform JIT execution paths were not separately exercised in this environment.
