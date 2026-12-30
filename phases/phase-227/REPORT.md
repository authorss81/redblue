# Phase 227 — Zero-Allocation Reused Loop-Turn Scopes

## What changed
| File | Lines | What |
|---|---|---|
| src/value.rs | +106 −3 | `CapturedScope` keeps a recycled key-string cache for `clear_for_reuse`, `insert_reusing`, and `remove_reusing`; custom `Clone` detaches the cache from closure snapshots; weak/from/iter constructors initialized; `clear_for_reuse` refuses both shared and weak-handled scopes so a cached weak view can never upgrade to a later turn's bindings; shared/captured scopes are never cleared in place and still release-note through `note_released_scope`-equivalent marking. |
| src/interpreter.rs | +57 −15 | `Vm` pools cleared uncontested scopes in a bounded `recycled_locals` (`push_scope`/`pop_scope`/`truncate_locals`, cap 8), local and module-local binding writes use `insert_reusing`, and existing globals update in place via `set_global_str`. |
| src/bytecode/vm.rs | +128 −32 | Loop-turn scope slots clear in place through `clear_local_scope`/`insert_reusing` and detach captured or weak-handled scopes; `PendingStore` names are recycled between `STORE` runs and on multiple-assignment rollback in a bounded pool (cap 16); `drop_binding` reuses/removes keys via `remove_reusing`; variable names are borrowed from the frame chunk (`with_constant_text`) for `Load`/`Store`/`Drop`; existing globals update in place via `set_global_str`. |
| tests/phase_227_loop_scope_overhead_test.rs | +473 −0 | Counting-allocator suite with 8 both-engine tests pinning flat per-turn allocations in the default hot-loop-profiling mode and phase-217 scope semantics, plus malformed constant-pool span coverage. |
| docs/PERFORMANCE_HISTORY.md | +82 −0 | Phase 227 mechanism, hardware, allocation counts, release before/after timings, fixed-point parity, and reproduction commands. |

## Tests added
| Test | Edge class covered |
|---|---|
| `edge_non_capturing_for_each_loop_allocates_nothing_per_turn_on_both_engines` | per-turn allocation growth on both engines (interpreter 1020 vs 20 turns; default-profiling bytecode 2100 vs 1100 turns, both above threshold, within 16 allocations) |
| `edge_non_capturing_while_loop_allocates_nothing_per_turn_on_both_engines` | non-`for each` loop allocation parity on both engines (same above-threshold default-profiling bytecode check) |
| `edge_default_hot_loop_profiling_keeps_per_turn_allocations_flat_above_threshold` | pins default threshold 1000, profiler enabled, threshold lowering exercised, and flat 1100-vs-2100-turn allocations in the shipped bytecode mode |
| `edge_reused_scope_keeps_empty_singleton_and_unicode_turn_captures_distinct_on_both_engines` | empty iterable, singleton turn, Unicode/empty text turn captures |
| `edge_failed_turn_does_not_corrupt_reused_scope_on_both_engines` | out-of-bounds caught inside a turn, type mismatch runtime failure, clean recovery |
| `edge_malformed_loop_source_and_iteration_limit_fail_cleanly_on_both_engines` | malformed loop header parser/compiler error, iteration-limit failure on both engines |
| `edge_nested_loops_and_recursive_calls_keep_reused_scopes_isolated_on_both_engines` | nested `for each` captures, recursive call isolation, body-local invisibility after loop with failure assertion |
| `edge_malformed_constant_text_instructions_report_instruction_span` | malformed `.rbc` `LOAD`/`STORE`/`DROP` constant-pool type and out-of-range errors keep the instruction span |
| `edge_clear_for_reuse_refuses_scope_with_weak_handle` | empty and populated scopes with a live downgrade handle refuse in-place clear, leaving bindings untouched; dropping the last strong handle kills the weak handle |
| `edge_popped_module_runtime_scope_with_live_weak_cache_handle_is_not_recycled` | tree-walker module runtime scope pop with a live cached weak handle drops the map and never enters `recycled_locals` |
| `edge_recycled_locals_pool_is_bounded` | 40 nested scopes popped leave the tree-walker reuse pool capped at 8 |
| `edge_clearing_local_scope_with_live_weak_cache_handle_detaches_instead` | bytecode in-place loop-scope clear with a live cached weak handle detaches and kills the weak handle |
| `edge_rollback_pending_stores_recycles_names_and_bounds_pool` | rolled-back multiple assignment restores bindings, recycles both pending names, and keeps the store-name pool capped at 16 |

## Edge-case matrix
- empty — covered: empty `for each i in []` runs zero turns in `edge_reused_scope_keeps_empty_singleton_and_unicode_turn_captures_distinct_on_both_engines`.
- singleton — covered: singleton `[7]` turn captures its own closure value in the same test.
- boundary — covered: 20-turn vs 1020-turn allocation boundary has flat counts on both engines; single-iteration and last-turn captures stay isolated.
- out_of_bounds — covered: `[10, 20][i]` out-of-bounds failure inside a `try` is caught cleanly and `xs[i]` reports `Index 1 is out of bounds` on both engines.
- type_mismatch — covered: `i + "one"` fails with `Cannot add non-numbers` on both engines.
- numeric_boundary — N/A: no arithmetic, comparison, or numeric parsing behavior changed; existing `edge_numeric_boundaries_inside_a_closure_are_unchanged` remains green.
- unicode — covered: `""`, `"café 🚀"`, and `"漢字"` turn labels capture distinctly.
- nesting_recursion — covered: nested `for each` loops with closures plus recursive `fact` in `edge_nested_loops_and_recursive_calls_keep_reused_scopes_isolated_on_both_engines`.
- duplicate_missing_keys — N/A: record/field key semantics are unchanged; `CapturedScope` remains a unique-key `IndexMap` and recycled strings are only reintroduced for an absent binding name.
- malformed_input — covered: truncated `for each i from 1 to` is rejected by both parser and compiler in `edge_malformed_loop_source_and_iteration_limit_fail_cleanly_on_both_engines`.
- resource_limit — covered: `with_max_iterations(5)` stops a 10-turn loop with `Maximum of 5 iterations` on both engines; allocation test forbids unbounded per-turn scope allocation.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1167 passed, 0 failed |
| cargo test --test phase_227_loop_scope_overhead_test | 8 passed, 0 failed |
| cargo test --test closure_capture_test | 67 passed, 0 failed |
| cargo test --test multiple_assignment_test | 44 passed, 0 failed |
| cargo test --test closure_capture_test --test multiple_assignment_test --test constant_test --test module_system_test --test phase_218_module_resolution_visibility_test --test phase_226_module_resolution_edge_test --test phase_153_cycle_collector_test --test phase_149_allocation_test --test phase_219_nan_boxing_test --test phase_187_escape_test | 375 passed, 0 failed across the listed targets (67+44+20+84+66+2+31+20+11+30) |
| cargo test --test for_range_test | 31 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-227" | pass (PREFLIGHT CLEAN, exit 0) |

## Invariants touched
- No language syntax or `Value`/`Error` public enum shapes changed.
- Phase-217 semantics are preserved: a `for each` / `for ... from` turn still opens a fresh lexical scope, body-local names remain invisible after the loop, and closures capture each turn's value. Only uncontested scopes are cleared and reused; any scope shared with a closure snapshot is detached/replaced instead.
- `.rbc` output is unchanged: `rb compile` from the baseline commit `27dd185` and the phase-227 binary produce byte-identical output on a closure-capturing loop program, and both engines print identical results.
- Hot-loop profiling remains enabled by default; the allocation tests measure above-threshold turn counts (1100 vs 2100) so the one-time threshold-1000 lowering allocation cancels out without disabling the shipped default path.

## Known gaps / follow-ups
- `list_sum_50k` remains on the documented bytecode/list-builtin fallback exemption and measured near the reviewed 0.50x floor (0.481x JIT / 0.468x AOT in this run; pre-existing F-216-01, not a new regression from loop-scope reuse).
- Hot-loop profiling performs a one-time allocation when a loop crosses its threshold; that is unrelated to per-turn loop scope allocation and remains out of scope.
