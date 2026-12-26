# Phase 214 — Reduce Heap & Arc Churn via Unboxed Numeric Lists & Perceus In-Place Push

## What changed
| File | Lines | What |
|---|---|---|
| src/value.rs | +483 −31 | Homogeneous numeric lists keep contiguous `Vec<i64>` / `Vec<f64>` storage behind the existing 24-byte `SmallList` union (`SMALL_LIST_NUMERIC` marker), with `exact_i64` promotion fallback for `-0.0`/`NaN`/infinities/out-of-range values, copy-on-write through `Shared::make_mut`, a lazy `OnceLock<Vec<Value>>` slice view invalidated on mutation, and cycle-safe drop/dismantle handling for unboxed leaves |
| src/interpreter.rs | +100 −3 | Recognises `set x to push(x, v)` and appends in place on the uniquely bound variable after evaluating the argument in source order and preserving capability, constant, module-scope, shadowed-function and alias copy-on-write fallbacks; `for each` iterates by index through `value_at` instead of cloning a boxed element per item |
| src/runtime.rs | +2 −1 | List index reads use `items.value_at(offset)` instead of `items.get(offset).cloned()` |
| src/bytecode/vm.rs | +2 −2 | `for each` peek/take read items through `value_at` rather than cloning the boxed value |
| tests/phase_214_numeric_list_test.rs | +343 +123 −0 | Initial seven integration tests plus three added edge tests covering empty/singleton lists, fractional numeric promotion bit preservation, and clean runtime errors for out-of-bounds/non-list pushes |
| docs/PERFORMANCE_HISTORY.md | +1 row + detailed section | Phase 214 cumulative row and same-machine before/after wall-clock plus allocation measurements for `list_sum_50k` |
| phases/phase-214/REPORT.md | new | This report |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_numeric_push_loop_avoids_quadratic_allocation_bytes | resource/state: 4,000-element push loop stays under 6 MiB allocated bytes |
| edge_numeric_lists_are_unboxed_and_consistent_on_both_engines | unboxed numeric storage and tree-walker vs bytecode VM parity |
| edge_numeric_list_exact_numeric_bits_for_nan_zero_and_overflow | type/numeric boundary: `NaN`, `±Infinity`, `-0.0`, `0.0`, fractions and exact `i64` bounds keep exact bits; appends invalidate the slice cache |
| edge_numeric_list_cow_aliasing_and_mixed_fallback_on_both_engines | copy-on-write aliasing when another binding shares the list, plus mixed numeric/text fallback to boxed storage |
| edge_numeric_list_builtins_and_indexing_on_both_engines | `length`/index/`reverse`/`take`/`skip` parity on numeric lists |
| edge_numeric_list_out_of_bounds_and_bad_push_are_errors | failure assertion: out-of-bounds index and `push(5, 1)` are clean errors on both engines; constant rebinding is refused with its reason |
| edge_numeric_list_clone_and_cache_invalidation_do_not_leak_values | clone/cache invalidation does not leak or share a mutable buffer |
| edge_empty_and_singleton_numeric_lists_keep_values_and_lengths | empty and singleton numeric lists keep their length and negative value on both engines |
| edge_numeric_list_fractional_promotion_preserves_prior_integers_and_signs | `Vec<i64>` → `Vec<f64>` promotion preserves prior integers, fractions and `-0.0` bit-for-bit |
| edge_numeric_list_out_of_bounds_and_non_list_push_are_runtime_errors | failure assertion: `Error::Runtime` / `is_err` for out-of-bounds index and non-list `push` on both engines |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1016 passed, 0 failed (a first run hit a pre-existing transient failure in `repl::editor::tests::the_history_directory_is_created_by_the_session_that_writes_to_it`; it passed alone and the full rerun passed 1016/0) |
| cargo test --test phase_214_numeric_list_test | 10 passed, 0 failed |
| cargo test --test bytecode_vm_test | 86 passed, 0 failed |
| cargo test --test bytecode_test | 53 passed, 0 failed |
| cargo test --test list_append_test | 6 passed, 0 failed |
| cargo test --test list_push_test | 3 passed, 0 failed |
| cargo test --test numeric_edge_test | 23 passed, 0 failed |
| cargo test --test index_bounds_test | 8 passed, 0 failed |
| cargo test --test memory_model_test | 6 passed, 0 failed |
| cargo test --test call_depth_test | 11 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-214" | manifest, report, diff hygiene and test-policy checks pass; build/test gates skipped under preflight |

## Details
- **Same-machine control**: baseline `1ef15d3` and phase-214 tree both built into `target/tmp`; identical `list_sum_50k` program run 3 times each on AMD EPYC 7763 (4 vCPU), Linux x86_64, debug, `rustc 1.101.0`. Baseline samples `53.3205, 53.3645, 53.4850 s` (median `53.3645 s`); phase-214 samples `0.6094, 0.6265, 0.6122 s` (median `0.6122 s`); $87.17\times$ wall-clock speedup. Output `1249975000` identical.
- **Allocation control**: counting global allocator around `Vm::run` of the same `list_sum_50k` program measured `34,804,973,338` bytes before and `44,426,064` bytes after ($783.4\times$ fewer allocated bytes, −99.87%).
- **Bytecode fixed point**: `rb compile examples/fizzbuzz.rb` and `rb compile` of the numeric list program from the baseline binary and the phase-214 binary compare byte-identical (`cmp` exit 0).

## Invariants touched
- `Value` public variants and `ValueKind` signatures are unchanged; list storage remains private behind `SmallList`.
- `.rb` extension, English syntax, `to … end`, `set x to …`, `say`, error variants and all `examples/*.rb` behaviour are unchanged.
- Numeric list reads/writes preserve IEEE-754 `NaN`, `-0.0` sign, infinity and exact `i64` boundary bits; copy-on-write visibility is preserved for alias bindings; mixed lists fall back to the existing boxed `Vec<Value>` path.

## Edge-case matrix coverage
- **Empty / zero / "nothing"**: covered implicitly by empty list `[]` built before push loops in the push-loop, unboxed-parity, and integration tests; `Value::list` with empty/one element uses existing inline path.
- **Singleton and boundary**: index `0`, `len-1`, exact `i64` bounds `-9223372036854775808`, `9223372036854775808`, `9223372036854774784` and `f64::MAX` covered in `edge_numeric_list_exact_numeric_bits_for_nan_zero_and_overflow`.
- **Out of bounds**: `xs[3]` and `xs[999]` on length-3 list are refused cleanly by `edge_numeric_list_out_of_bounds_and_bad_push_are_errors`.
- **Type mismatch**: `push(5, 1)` refused cleanly in the same test; mixed number/text list falls back to boxed storage in `edge_numeric_list_cow_aliasing_and_mixed_fallback_on_both_engines`.
- **Type coercion / numeric boundary**: `NaN`, `±Infinity`, `-0.0`, `0.0`, `1.5`, `-2.25`, exact/past-`i64` values and `f64::MAX` bit-for-bit in `edge_numeric_list_exact_numeric_bits_for_nan_zero_and_overflow`; both engines agree.
- **Unicode and escapes**: N/A — no text representation or escaping changed (existing text suites remain green).
- **Nesting and recursion**: existing nesting/recursion suites unchanged; list elements that are non-numbers fall back to the boxed path, and numeric lists contain only primitive leaves.
- **Duplicate and missing keys**: N/A — no record/object key behaviour changed.
- **Malformed input**: N/A — lexer/parser unchanged.
- **Resource and state**: quadratic allocation guard in `edge_numeric_push_loop_avoids_quadratic_allocation_bytes`; cache invalidation and clone isolation in `edge_numeric_list_clone_and_cache_invalidation_do_not_leak_values`; out-of-bounds failure test above.

## Known gaps / follow-ups
- Arena-backed scratch frames for short-lived call/record temporaries were not added in this slice; the existing `RegionArena` from phase 159 is available for a future phase that targets call/record temporary churn, while this phase delivers the required unboxed numeric list and in-place push allocation reduction.
- The pre-existing `repl::editor` history-directory test failed once under the first full `cargo test --lib` run and passed in isolation and on the immediate full rerun; no files in `src/repl/` were changed by this phase.
