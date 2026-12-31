# Phase 341 — MEM-001 Layer 1: Inline Value(u64) Zero-RC Audit and Exit Leak-Verifier Harness

## What changed
| File | Lines | What |
|---|---|---|
| src/value.rs | +726 −12 | Opt-in `LeakVerification` window with single-owner thread enforcement (concurrent foreign windows return `LeakVerificationError::ConcurrentWindow`, nested same-thread windows remain supported), identity-based `LeakSnapshot`/`LeakReport` additions for nodes, indirect entries and detached registry slots so same-kind replace leaks are not masked by zero signed deltas, per-window indirect-imbalance detection, `LeakSnapshot`/`LeakReport` signed per-kind/total deltas with asymmetric cleanup handling, live `CycleCell` tracking via `encode_heap_arc`/`kind_mut` and removal in `CycleCell::drop`/`into_inner`, RC-operation counter for scalar zero-RC proofs, indirect side-table and detached `RegistrySlot` accounting, snapshots serialized under the cycle-collection lock and indirect counter loaded under the side-table lock, unit tests for fabricated/replaced indirect entries, unbalanced counters and concurrent indirect updates |
| src/lib.rs | +152 −11 | `rb run --leak-verify` flag and `REDBLUE_LEAK_VERIFY` env opt-in, exit verification in the file-run path with cycle collection and loud failure reporting that is never swallowed by `sys.exit(0)`, public re-exports including `LeakVerificationError`, option/env parsing tests plus concurrent-window propagation through the file-run helper, and help usage documenting both opt-ins |
| tests/phase_341_leak_verifier_test.rs | +964 | 20 integration tests covering scalar zero-allocation/zero-RC paths with a heap-allocation positive control, overlapping verifier windows, concurrent foreign-window refusal, clean dual-engine runs, intentional leaked cycle with kind breakdown, detached registry slot reporting/pruning, indirect/detached failure assertions, staged slot cleanliness, signed delta consistency, same-kind replacement identity detection, pre-existing-vs-new imbalance handling, deferred tracking of fresh `KindMut` nodes, concurrent worker mutation during owner snapshots and finish, and CLI flag/env clean-pass, runtime-error preservation, combined runtime-error-plus-leak reporting plus loud-leak-failure paths including `sys.exit(0)` |
| src/value.rs (round 2) | +19 −5 | Delayed leak tracking of a `KindMut` fresh heap node until `KindMut::drop` after the mutation completes; keeps snapshots from reading the cell while `deref_mut` holds its `&mut` |
| docs/PERFORMANCE_HISTORY.md | +60 | Phase 341 scalar baseline, exit leak-verifier baseline and same-machine default-run before/after benchmark medians with hardware profile |
| phases/phase-341/REPORT.md | new | This report |

## Tests added
| Test | Edge class covered |
|---|---|
| tests/phase_341_leak_verifier_test.rs::edge_scalar_paths_allocate_zero_and_perform_zero_rc_operations | empty/nothing, numeric_boundary (NaN, -0.0, +/-Infinity, 2^53), allocations/RC = 0, positive control that a heap `Value::list` increments the armed allocation counter |
| tests/phase_341_leak_verifier_test.rs::edge_rc_operation_counter_observes_heap_clones_and_drops | instrumentation sanity (heap clone/drop increments RC counter) |
| tests/phase_341_leak_verifier_test.rs::edge_overlapping_windows_keep_tracking_active_until_the_last_closes | failure assertion: outer window finishing while inner window stays open leaves tracking/map intact and both report the leaked cycle |
| tests/phase_341_leak_verifier_test.rs::edge_sys_exit_zero_cannot_swallow_a_detected_leak | failure assertion: program leaking a `window.open` handle then calling `sys.exit(0)` exits non-zero with the leak message under `--leak-verify` |
| tests/phase_341_leak_verifier_test.rs::edge_clean_programs_report_zero_leaks_on_both_engines | singleton, nesting_recursion (closure), malformed/error runtime (`1 / 0`), both engines |
| tests/phase_341_leak_verifier_test.rs::edge_intentional_leaked_cycle_fails_with_exact_kind_breakdown | failure assertion: leaked CycleCell cycle -> /-net nodes=1, record=1, loud message; reclaimed after release |
| tests/phase_341_leak_verifier_test.rs::edge_detached_registry_slot_is_reported_and_pruned_after_release | failure assertion: retained detached RegistrySlot reported and pruned after drop+collect |
| tests/phase_341_leak_verifier_test.rs::failure_leak_report_rejects_unbalanced_indirect_and_detached_counts | failure assertion: unbalanced indirect side table and detached slot reject clean report |
| tests/phase_341_leak_verifier_test.rs::edge_cli_leak_verify_flag_and_env_run_clean_program | CLI `--leak-verify` and env switch on clean program |
| tests/phase_341_leak_verifier_test.rs::edge_cli_leak_verify_reports_runtime_error_and_leak_together | failure assertion: caught `sys.exit(7)` then `1 / 0` with a leaking `window.open` handle prints both `Division by zero` and `Memory leak detected at exit` and exits with the error status 1 rather than the requested 7 |
| tests/phase_341_leak_verifier_test.rs::edge_cli_leak_verify_flag_and_env_fail_loudly_on_leak | failure assertion: leaking `window.open` handle succeeds without opt-in, but `--leak-verify` and `REDBLUE_LEAK_VERIFY=1` both exit non-zero with `Memory leak detected at exit` |
| tests/phase_341_leak_verifier_test.rs::edge_leak_report_keeps_signed_deltas_consistent_with_snapshot_totals | signed per-kind deltas preserved (negative record delta, positive list delta), total agrees with snapshot totals, cleanup-only negative delta stays clean |
| tests/phase_341_leak_verifier_test.rs::edge_same_kind_release_plus_leak_is_not_masked_by_zero_signed_net | failure assertion: baseline record released while a new record leaks gives signed net 0 but `new_live_nodes=1` and fails clean check |
| tests/phase_341_leak_verifier_test.rs::edge_concurrent_window_from_another_thread_is_refused_without_breaking_nesting | failure assertion: second thread's `start()` returns `ConcurrentWindow` error; same-owner nesting and reopen after release still work |
| tests/phase_341_leak_verifier_test.rs::failure_report_treats_only_new_indirect_imbalance_and_identity_additions_as_leaks | failure assertion: replaced node/indirect/detached identities fail at zero signed net, pre-existing imbalance stays clean, newly introduced imbalance fails |
| tests/phase_341_leak_verifier_test.rs::edge_clean_staged_slot_reports_zero_after_drop_and_collection | boundary/singleton staged record slot clean after drop and collection |
| tests/phase_341_leak_verifier_test.rs::edge_worker_mutating_node_while_owner_snapshots_is_safe | concurrency: worker mutates a `ValueKind` through `kind_mut` while owner snapshots repeatedly; only complete node kinds observed and window finishes clean |
| tests/phase_341_leak_verifier_test.rs::edge_mutated_fresh_node_is_untracked_until_kind_mut_drops | boundary/concurrency: fresh `KindMut` node is invisible to snapshots while the guard is held and tracked after drop |
| tests/phase_341_leak_verifier_test.rs::edge_worker_mutation_during_finish_reports_leaked_node | failure assertion: owner `finish()` while worker mutates concurrently reports the independently leaked record node with `expect_err` |
| src/value.rs::representation_invariants_tests::edge_leak_snapshot_detects_a_leaked_indirect_side_table_entry | failure assertion: fabricated TAG_HEAP_INDIRECT entry counted |
| src/value.rs::representation_invariants_tests::edge_leak_snapshot_detects_an_unbalanced_indirect_counter | failure assertion: counter/table mismatch sets unbalanced=true |
| src/value.rs::representation_invariants_tests::edge_leak_snapshot_detects_replaced_indirect_entry_at_same_address | failure assertion: side-table entry replaced at the same address has zero signed net but `new_indirect_entries=1` and fails |
| src/value.rs::representation_invariants_tests::edge_leak_snapshot_stays_balanced_under_concurrent_indirect_updates | concurrency: concurrent register/unregister workers never let a snapshot observe an unbalanced counter/table |
| src/lib.rs::run_engine_tests::edge_file_run_propagates_concurrent_leak_verifier_refusal | failure assertion: `ConcurrentWindow` from `LeakVerification::start()` is surfaced through the file-run helper |
| tests/phase_341_leak_verifier_test.rs::edge_cli_leak_verify_reports_runtime_error_with_zero_leaks | failure assertion: runtime error under `--leak-verify` exits non-zero with the original diagnostic and no fabricated leak message |
| src/lib.rs::run_engine_tests::edge_run_options_accepts_leak_verify_before_and_refuses_it_after | malformed_input: flag after file refused unless `--` separator |
| src/lib.rs::run_engine_tests::edge_leak_verify_env_value_accepts_only_truthy_spellings | malformed_input: only truthy env spellings opt in |

## Edge-case matrix
- empty / zero / "nothing" — covered: `Value::Nothing`, `Value::from_kind(ValueKind::Nothing)`, zero `-0.0`/`+0.0` in scalar test; clean empty/zero runs.
- singleton — covered: singleton staged record and detached slot tests; one leaked cycle node counts exactly 1.
- boundary — covered: 2^53 boundary, scalar/nesting boundaries in scalar and staged tests; `--` argument separator boundary.
- out_of_bounds — N/A: this phase adds accounting instrumentation and an opt-in verifier; no language indexing or collection bounds path changes.
- type_mismatch — N/A: no type-coercion/type-error behavior changes; scalar kind comparisons tested directly.
- numeric_boundary — covered: canonical NaN inequality, -0.0/+0.0 bits, +/-Infinity, 2^53 exactness, `1 / 0` error path on both engines.
- unicode — N/A: no string/text encoding or formatting behavior is changed; node-kind names are ASCII constants tested via report strings.
- nesting_recursion — covered: nested closure value returned and called on both engines; leaked self-referential record cycle.
- duplicate_missing_keys — N/A: record field-map behavior is unchanged; record construction/cleanup covered on both engines.
- malformed_input — covered: unknown/after-file `--leak-verify` flag refusal, truthy env parsing, invalid runtime program (`1 / 0`) exits cleanly with zero leaks.
- resource_limit — covered: opt-in instrumentation is disabled by default with only an atomic load on heap paths and zero allocations/RC ops on inline scalars; detached slot with retained node is reported.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1174 passed, 0 failed |
| cargo test --test phase_341_leak_verifier_test | 20 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-341" | PREFLIGHT CLEAN (diff-based checks only; no build run) |

## Invariants touched
- None: inline `Value(u64)` layout, language syntax/semantics, error types and built-in behavior are unchanged. Leak tracking is opt-in and disabled by default; indirect side-table and registry accounting are read-only observations that only report detached `RegistrySlot`s still retaining live nodes, and pruning happens solely in `collect_cycles`.

## Known gaps / follow-ups
- Live `CycleCell` tracking starts at `LeakVerification::start`; nodes allocated before the window opens are not retroactively enumerated (intentional, the harness wraps one execution). Indirect side-table and detached-registry snapshots remain process-wide observations, while identity comparisons prevent same-kind replacements from being masked by zero signed deltas.
- Only one thread may own an active `LeakVerification` window at a time; nested windows on that same thread are supported and worker threads the owner spawns are tracked within the window. A concurrent `start()` from another thread returns `LeakVerificationError::ConcurrentWindow` rather than sharing/masking state.
- Existing `tests/phase_153_cycle_collector_test.rs::edge_deeply_nested_acyclic_chain_is_walked_without_recursion` is slow in debug mode (>90s on this runner, both before and after this phase's changes); no behavior change or regression from this phase. Full gate runs in the dispatcher.
