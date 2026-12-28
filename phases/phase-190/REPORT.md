# Phase 190 — Automatic Work-Stealing Loop Parallelization

## What changed
| File | Lines | What |
|---|---|---|
| `src/parser.rs` | +82 −7 | Added contextual `parallel for each x in <list> ... end` parsing (`Statement::ParallelForEach`, `BlockStarter::ParallelFor`, and block-depth lookahead); `parallel` remains an ordinary identifier unless `for` follows on the same line. Numeric range parallel loops are refused with a parser error. |
| `src/analyzer.rs` | +233 −22 | Added parallel-body scope barriers that reject `set` assignments to outer variables and shared record/object fields, reject `break`/`skip`/`return`/`give back` directly in a parallel body, and treat fresh names inside a parallel body as iteration-local rather than program-global; the later-name pre-pass no longer treats declarations inside callable/module/test bodies as outer bindings, so loop-local names cannot collide with unrelated function locals. |
| `src/parallel.rs` | +517 | Added collection-call validation (`parse_collection_call`), deterministic chunk planning independent of core count, bounded worker planning, a single-task fast path, program-wide collection worker reservation, work-stealing execution via the phase-169 `Scheduler` with ordered `TaskResult` collection, the shared atomic step budget (`SharedStepBudget`, `charge_shared_step`) plus deterministic per-chunk step allowances (`planned_chunk_step_allowance`) and ordered accounting helpers (`advance_shared_steps`, per-item `ItemOutcome::steps`), private output-budget charging (`charge_output_budget`) with cumulative per-chunk byte tracking (`accumulate_output_bytes`), output-limit error matching, and the hidden native receiver for contextual `parallel for each` lowering. |
| `src/channel.rs` | +81 | Added RAII collection worker reservations that intersect requested workers with the shared `MAX_LIVE_PARALLEL_WORKERS` budget and refuse with `Limit` when exhausted, with a unit test proving release on drop. |
| `src/interpreter.rs` | +517 −19 | Added `Statement::ParallelForEach` execution directly through `run_parallel_collection` and `parallel.for_each`, `parallel.map`, `parallel.reduce` methods over isolated forked VMs that preserve enclosing locals, with each chunk assigned a deterministic share of the remaining step budget and per-item private step counters whose usage is charged deterministically in item order during the ordered merge, deterministic per-chunk private output budgets seeded from the parent's committed `output_bytes`/`output_full` and carried cumulatively across the items of each chunk with no shared atomic admission, ordered output/error merging as the sole output-admission point, ordered reduction, output-limit enforcement, and method-named iteration-limit refusals. |
| `src/bytecode/vm.rs` | +532 −19 | Matched the tree-walking VM with bytecode collection dispatch, forked worker bytecode VMs preserving enclosing locals, the same deterministic per-chunk step allowance and per-item private step counters charged in item order at the merge, deterministic per-chunk private output budgets seeded from the parent's committed output bytes and carried cumulatively across each chunk's items with no shared atomic admission, ordered output/error merging as the sole output-admission point, native OSR output validation/commit against the private budget, ordered reduction, output-limit enforcement, and method-named iteration-limit refusals. |
| `src/bytecode/codegen.rs` | +24 | Lowered `Statement::ParallelForEach` to the hidden `$parallel.for_each(iterable, function_literal)` call shape so both engines share the same collection pipeline semantics without resolving a user-shadowable `parallel` variable. |
| `src/formatter.rs` | +13 | Added canonical formatting for `ParallelForEach`. |
| `src/linter.rs` | +5 | Treatment of `ParallelForEach` variables/body in the linter's loop scope handling. |
| `src/bundle.rs` | +2 | Included `ParallelForEach` bodies in bundle statement walking. |
| `src/testing/coverage.rs` | +1 | Included `ParallelForEach` bodies in coverage walking. |
| `src/repl/introspect.rs` | +3 −1 | Added `parallel for each` statement keyword and call-walking support for its iterable/body. |
| `src/repl/weight.rs` | +5 | Included `ParallelForEach` iterable/body in REPL memory-weight walking. |
| `SPEC.md` | +39 −4 | Documented the parallel loop, pure-body rule, contextual `parallel` word, ordered map/reduce helpers, and updated the async/keyword notes so they no longer claim `parallel for each` is unimplemented. |
| `docs/GRAMMAR.md` | +11 −4 | Documented the implemented contextual loop alongside loop statements without adding an unimplemented production; clarified the async legacy form remains not implemented. |
| `tests/doc_blocks_{runs,fragments,known_fail}.txt` | line-key updates | Re-keyed existing documentation blocks shifted by the SPEC.md/GRAMMAR.md additions and the runnable `set items` binding; the `parallel for each` example is classified as RUNS |
| `tests/stdlib_signature_docs_test.rs` | +3 −3 | Re-keyed the `SPEC.md` `finally` block line number from 1209 to 1241 after the SPEC additions and the runnable parallel-loop binding shifted it; the test still executes the same documented block. |
| `tests/phase_190_parallel_loop_test.rs` | +1054 | Added 31 integration tests covering ordering, deterministic map/reduce, empty/singleton inputs, worker errors, out-of-bounds, analyzer outer-mutation/forward-declaration and control-flow rejection, loop-local/function-local name collision allowance, isolated called mutation, nested callable outer-assignment allowance, type/arity errors, iteration limits and method naming, shared in-flight step budgets with deterministic per-chunk partitioning, chunk-bounded work, aggregate output caps including newline byte accounting and repeated-run determinism, deterministic in-flight output limits with exact per-item statuses, chunk-boundary ordering, enclosing-local reads, shadowing-resistant loop syntax, malformed syntax, nesting, Unicode, identifier `parallel`, and formatter round-trip across both engines. |

## Tests added
| Test | Edge class covered |
|---|---|
| `parallel_for_each_preserves_item_order_in_output` | happy path / ordering: 12 items across chunks print in item order on both engines |
| `parallel_map_and_reduce_are_ordered_and_deterministic` | ordering / numeric / unicode: indexed map boundaries, ordered sum and text reduce, Unicode items, repeated runs match |
| `edge_parallel_empty_and_singleton_lists` | empty / singleton: empty loop and map, singleton map, empty reduce with start, singleton reduce with/without start |
| `edge_parallel_reduce_empty_without_start_is_rejected` | empty / failure: empty reduce without start produces the clean refusal on both engines |
| `edge_parallel_worker_error_propagates_in_item_order` | error propagation / numeric boundary: `10 / 0` in a worker fails with `Division by zero`; prior ordered output `"5"` is preserved |
| `edge_parallel_out_of_bounds_worker_error_is_clean` | out_of_bounds / failure: index `99` on a 2-item list is a clean runtime error, not a panic |
| `edge_parallel_outer_mutation_rejected_by_analyzer` | mutable shared state: outer variable assignment and outer record field assignment are refused by the analyzer with explicit messages |
| `edge_parallel_called_mutation_stays_isolated` | mutable shared state isolation: a function that mutates an outer binding runs on isolated worker VMs and leaves the parent binding unchanged |
| `edge_parallel_type_mismatch_and_wrong_arity_are_clean` | type_mismatch / malformed input: non-list iterables and wrong callback arity are clean refusals |
| `edge_parallel_iteration_limit_is_enforced` | resource_limit: `max_iterations = 2` stops a 5-item parallel loop before any item runs, on both engines |
| `edge_parallel_malformed_syntax_is_rejected` | malformed_input / failure: parallel numeric ranges, missing `end`, and missing loop variable are parser errors |
| `edge_parallel_nested_loops_and_parenthesized_identifiers` | nesting_recursion / contextual identifier: nested parallel loops and `parallel` used as a variable still work |
| `edge_parallel_reduce_small_list_matches_left_fold` | boundary / reduction order: non-associative subtraction over a small list matches sequential left folding with and without a start |
| `edge_parallel_loop_local_binding_does_not_leak` | failure / isolation: a variable bound inside a parallel body is iteration-local and referencing it after the loop is a clean unknown-variable error |
| `edge_parallel_for_each_non_callable_callback_is_clean` | type_mismatch / failure: `parallel.for_each` with a number callback is a clean runtime error, not a panic |
| `parallel_for_each_formats_canonically_and_round_trips` | formatter coverage: canonical `parallel for each` output is idempotent and parses back |
| `edge_parallel_collection_workers_share_one_step_budget` | resource_limit: map and reduce workers share one program step budget and refuse with the same `Step budget` error on both engines |
| `edge_parallel_bounded_step_budget_is_shared_in_flight` | resource_limit / determinism: 20 repeated tight-budget `parallel.map` runs produce byte-identical outcomes and output within each engine, match the error message and output across both engines, and expose only a bounded contiguous item prefix |
| `edge_parallel_map_enforces_output_limit_in_flight` | resource_limit / determinism: uncaught overflow fails cleanly within the program output cap; caught per-item overflow deterministically keeps the parent's four million-byte lines plus `item 2`, `item 3`, and exact statuses `3`, `caught`, `ok`, `ok` in item order on both engines |
| `edge_parallel_body_reads_enclosing_function_local` | nesting_recursion: parallel loop, map, and run bodies read enclosing function parameters and locals on both engines |
| `edge_parallel_loop_is_not_shadowed_by_variable_named_parallel` | contextual identifier / scoping: `set parallel to 5` does not intercept a following `parallel for each` loop |
| `edge_parallel_iteration_limit_names_the_collection_method` | resource_limit / diagnostics: `parallel.map` and `parallel.reduce` iteration-limit refusals name their own collection method |
| `edge_parallel_body_rejects_break_skip_and_return` | malformed_input / control flow: analyzer rejects `break`, `skip`, `return` and `give back` in a parallel body while allowing them in nested ordinary loops and nested function literals |
| `edge_parallel_forward_declared_outer_binding_is_rejected` | mutable shared state / analyzer: a global assigned inside a parallel body is refused even when declared later, while a name bound only inside the body stays iteration-local |
| `edge_parallel_loop_local_collides_with_function_local_binding` | analyzer scoping / regression: a loop-local name may collide with a local `set` in a later function body without being misclassified as an outer binding |
| `edge_parallel_nested_callable_may_assign_outer_binding` | isolation / scoping: a function literal nested in a parallel body may shadow-assign an outer binding locally without mutating the parent |
| `edge_parallel_output_aggregate_cap_bounds_every_chunk` | resource_limit / aggregate cap / determinism: three 2 MB worker lines exceed the 4 MiB program cap and deterministically merge exactly the first two lines before failing on both engines across repeated runs |
| `edge_parallel_output_cap_counts_newline_bytes` | boundary / resource_limit / failure: five million-byte worker lines fail on the fifth line once newline bytes are counted, with bounded merged output on both engines |
| `edge_parallel_map_crosses_chunk_boundary_in_order` | boundary / ordering: a 70-item map crosses the chunk boundary and preserves first, middle, last, and total order on both engines |
| `edge_parallel_map_rejects_non_list_iterable_with_failure` | type_mismatch / failure: a non-list map iterable fails cleanly with the expected message on both engines |
| `edge_parallel_chunk_step_budget_bounds_work_per_chunk` | resource_limit / chunk isolation: a tight step budget bounds the work done per chunk identically on both engines |
| `edge_collection_worker_reservation_intersects_the_live_worker_budget` | resource_limit / unit: collection reservation intersects with the shared live-worker cap, refuses past it, and releases slots on drop |
| `edge_output_budget_accepts_exact_limit_and_stays_full` | boundary / resource_limit / unit: a private output budget accepts an exact-limit charge and refuses further charges once marked full |
| `edge_output_budget_error_is_clean` | failure / unit: a charge past the private output limit fails cleanly and leaves the byte count unchanged |
| `edge_output_budget_private_workers_do_not_share_admission` | determinism / unit: independent worker budgets admit the same line prefix regardless of scheduling |
| `edge_chunk_output_allowance_accumulates_across_items` | resource_limit / unit: a chunk carries its buffered output bytes across items and clamps at the limit, which the next item cannot reset |
| `edge_chunk_step_allowances_sum_to_remaining_budget` | resource_limit / determinism / unit: per-chunk step allowances partition the remaining program budget exactly so chunks cannot collectively spend 64x |
| `edge_shared_step_budget_charges_exactly_to_the_limit_across_threads` | numeric_boundary / concurrency / unit: four threads racing step charges spend exactly the shared limit and no more |
| `edge_parallel_map_workers_charge_the_enclosing_step_budget_in_flight` (tree-walking and bytecode) | resource_limit / unit: with the enclosing shared budget already exhausted, collection workers fail before executing their body and send nothing on a shared channel |
| `edge_spec_finally_cleanup_prints_before_the_uncaught_failure` (existing, re-keyed) | prose/doc pin: `SPEC.md` finally block still prints cleanup before the failure |

### Edge-case matrix

| Row | Status |
|---|---|
| empty | covered — `edge_parallel_empty_and_singleton_lists` pins empty `parallel for each`, empty `parallel.map`, and `parallel.reduce([], f, start)`; `edge_parallel_reduce_empty_without_start_is_rejected` pins the empty no-start refusal. |
| singleton | covered — `edge_parallel_empty_and_singleton_lists` pins `parallel.map([41], f)` and `parallel.reduce([5], f)` / `parallel.reduce([5], f, 10)`. |
| boundary | covered — map/reduce assertions address first and last element indices (`[0]`, `[7]`) and 12-item output crosses the chunking path when applicable; iteration-limit boundary is enforced. |
| out_of_bounds | covered — `edge_parallel_out_of_bounds_worker_error_is_clean` checks an out-of-bounds worker index produces the same clean `Index 99 is out of bounds` error (no panic) on both engines. |
| type_mismatch | covered — `edge_parallel_type_mismatch_and_wrong_arity_are_clean` covers a number as iterable and a zero-argument callback where one argument is required. |
| numeric_boundary | covered — `edge_parallel_worker_error_propagates_in_item_order` exercises division by zero (`Division by zero`) and normal division ordering; no arithmetic semantics were changed, and existing numeric-boundary suites remain green. |
| unicode | covered — `parallel_map_and_reduce_are_ordered_and_deterministic` maps `héllo`, `世界`, and `🎉` and asserts exact UTF-8 output. |
| nesting_recursion | covered — `edge_parallel_nested_loops_and_parenthesized_identifiers` nests `parallel for each` inside another and maps per-row lengths; worker fork isolation is also exercised through a called mutating function. |
| duplicate_missing_keys | N/A — this phase introduces no record/key collection semantics. Record field mutation rejection is still covered by `edge_parallel_outer_mutation_rejected_by_analyzer`. |
| malformed_input | covered — `edge_parallel_malformed_syntax_is_rejected` covers parallel range syntax, unclosed loops, and a missing binder; `edge_parallel_type_mismatch_and_wrong_arity_are_clean` covers non-list/wrong-arity runtime inputs. |
| resource_limit | covered — `edge_parallel_iteration_limit_is_enforced` proves `max_iterations` stops the parallel collection with a `Limit` error before output; `edge_parallel_collection_workers_share_one_step_budget`, `edge_parallel_bounded_step_budget_is_shared_in_flight`, and the two enclosing-budget worker tests cover deterministic shared step accounting; `edge_parallel_map_enforces_output_limit_in_flight` and `edge_chunk_output_allowance_accumulates_across_items` pin deterministic ordered output admission, cumulative per-chunk budgets, and exact per-item limit catches. |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1093 passed, 0 failed, 0 ignored |
| cargo test --doc | 2 passed, 0 failed, 0 ignored |
| cargo test --test phase_190_parallel_loop_test | 31 passed, 0 failed, 0 ignored |
| cargo test --test doc_blocks_test | 30 passed, 0 failed, 0 ignored |
| cargo test --test stdlib_signature_docs_test | 15 passed, 0 failed, 0 ignored |
| cargo test --test keyword_reservation_test | 50 passed, 0 failed, 0 ignored |
| cargo test --test parser_hardening_test | 29 passed, 0 failed, 0 ignored |
| cargo test --test linter_test | 55 passed, 0 failed, 0 ignored |
| cargo test --test phase_171_concurrency_test | 29 passed, 0 failed, 0 ignored |
| cargo test --test formatter_test | 77 passed, 0 failed, 0 ignored |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-190" | PREFLIGHT CLEAN (diff-based checks only) |

## Invariants touched
- Language surface adds the contextual `parallel for each ... in ... end` loop and `parallel.for_each` / `parallel.map` / `parallel.reduce` collection helpers. `parallel` remains a freed identifier everywhere else, and the lexer keyword table is unchanged.
- Existing `for each`, range loops, `parallel.run`, `channel`, `Value`, `Error`, and stdlib member tables are unchanged; both tree-walking and bytecode engines implement matching ordered behavior.
- Inside a `parallel for each` body, outer-variable and shared-field mutation is refused by the analyzer. Side effects performed by called functions run on isolated forked VM copies and are discarded from parent state.
- Worker output/error merge and map/reduce result ordering are deterministic in item-index order regardless of work-stealing schedule; chunk boundaries depend only on item count. Workers hold private per-chunk output budgets seeded from the parent's committed output and carried cumulatively across the items of a chunk, so each chunk buffers at most the program output limit and never admits output through a shared atomic; the ordered merge is the sole output-admission point. Each chunk gets a deterministic share of the remaining program step budget, and workers charge private step counters within that share while the ordered merge charges each item's usage in item order, so step exhaustion, total in-flight work, and the exposed output prefix are deterministic and independent of thread scheduling.

## Known gaps / follow-ups
- `parallel.reduce` uses parallel chunk partial folds combined in deterministic left-to-right chunk order, which is correct for associative reducers (sum, product, text concatenation); non-associative reducers over lists larger than 64 items can observe chunk grouping, which is explicitly documented in `SPEC.md` as the associative-reducer contract. Lists up to 64 items are reduced at per-item granularity and match sequential left folding exactly.
- The tree-walking and bytecode engines report the same message text and line for errors raised inside worker function literals, but retain the pre-existing bytecode column-1 span formatting versus the tree engine's column-precise span; tests compare message text and preserve ordered output.
- Parallel collection calls use a bounded scheduler pool per call (up to 16 workers, capped at 64 chunks); every collection reserves its real OS worker threads against the program-wide `MAX_LIVE_PARALLEL_WORKERS` budget and refuses with `Error::Limit` when exhausted, so nested loops cannot multiply threads without bound.
