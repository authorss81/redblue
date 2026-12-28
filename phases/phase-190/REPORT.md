# Phase 190 — Automatic Work-Stealing Loop Parallelization

## What changed
| File | Lines | What |
|---|---|---|
| `src/parser.rs` | +82 −7 | Added contextual `parallel for each x in <list> ... end` parsing (`Statement::ParallelForEach`, `BlockStarter::ParallelFor`, and block-depth lookahead); `parallel` remains an ordinary identifier unless `for` follows on the same line. Numeric range parallel loops are refused with a parser error. |
| `src/analyzer.rs` | +77 −1 | Added parallel-body scope barriers that reject `set` assignments to outer variables and shared record/object fields, plus fresh names inside a parallel body are iteration-local rather than program-global. |
| `src/parallel.rs` | +153 | Added collection-call validation (`parse_collection_call`), deterministic chunk planning independent of core count, bounded worker planning, a single-task fast path, and work-stealing execution via the phase-169 `Scheduler` with ordered `TaskResult` collection. |
| `src/interpreter.rs` | +237 | Added `Statement::ParallelForEach` execution and `parallel.for_each`, `parallel.map`, `parallel.reduce` methods over isolated forked VMs, ordered output/error merging, ordered reduction, output-limit enforcement, and iteration-limit enforcement. |
| `src/bytecode/vm.rs` | +237 | Matched the tree-walking VM with bytecode collection dispatch, forked worker bytecode VMs, ordered output/error merging, ordered reduction, output-limit enforcement, and iteration-limit enforcement. |
| `src/bytecode/codegen.rs` | +21 | Lowered `Statement::ParallelForEach` to the `parallel.for_each(iterable, function_literal)` call shape so both engines share the same collection pipeline semantics. |
| `src/formatter.rs` | +13 | Added canonical formatting for `ParallelForEach`. |
| `src/linter.rs` | +5 | Treatment of `ParallelForEach` variables/body in the linter's loop scope handling. |
| `src/bundle.rs` | +2 | Included `ParallelForEach` bodies in bundle statement walking. |
| `src/testing/coverage.rs` | +1 | Included `ParallelForEach` bodies in coverage walking. |
| `src/repl/introspect.rs` | +3 −1 | Added `parallel for each` statement keyword and call-walking support for its iterable/body. |
| `src/repl/weight.rs` | +5 | Included `ParallelForEach` iterable/body in REPL memory-weight walking. |
| `SPEC.md` | +38 −4 | Documented the parallel loop, pure-body rule, contextual `parallel` word, ordered map/reduce helpers, and updated the async/keyword notes so they no longer claim `parallel for each` is unimplemented. |
| `docs/GRAMMAR.md` | +11 −4 | Documented the implemented contextual loop alongside loop statements without adding an unimplemented production; clarified the async legacy form remains not implemented. |
| `tests/doc_blocks_{runs,fragments,known_fail}.txt` | line-key updates | Re-keyed existing documentation blocks shifted by the SPEC.md/GRAMMAR.md additions and classified the new `parallel for each` example as KNOWN-FAIL with its exact analyzer error |
| `tests/phase_190_parallel_loop_test.rs` | +412 | Added 16 integration tests covering ordering, deterministic map/reduce, empty/singleton inputs, worker errors, out-of-bounds, analyzer outer-mutation rejection, isolated called mutation, type/arity errors, iteration limits, malformed syntax, nesting, Unicode, identifier `parallel`, and formatter round-trip across both engines. |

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
| resource_limit | covered — `edge_parallel_iteration_limit_is_enforced` proves `max_iterations` stops the parallel collection with a `Limit` error before output; worker output limits are also charged while merging. |

## Gates
| Gate | Result |
|---|---|
| cargo test (fast suites total) | 1945 passed, 0 failed, 0 ignored |
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1082 passed, 0 failed, 0 ignored |
| cargo test --test phase_190_parallel_loop_test | 16 passed, 0 failed, 0 ignored |
| cargo test --test doc_blocks_test | 30 passed, 0 failed, 0 ignored |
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
- Worker output/error merge and map/reduce result ordering are deterministic in item-index order regardless of work-stealing schedule; chunk boundaries depend only on item count.

## Known gaps / follow-ups
- `parallel.reduce` uses parallel chunk partial folds combined in deterministic left-to-right chunk order, which is correct for associative reducers (sum, product, text concatenation); non-associative reducers over lists larger than 64 items can observe chunk grouping, which is explicitly documented in `SPEC.md` as the associative-reducer contract. Lists up to 64 items are reduced at per-item granularity and match sequential left folding exactly.
- The tree-walking and bytecode engines report the same message text and line for errors raised inside worker function literals, but retain the pre-existing bytecode column-1 span formatting versus the tree engine's column-precise span; tests compare message text and preserve ordered output.
- Parallel collection calls use a bounded scheduler pool per call (up to 16 workers, capped at 64 chunks); nested parallel loops create nested bounded pools rather than sharing a long-lived global rayon-style pool.
