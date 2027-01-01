# Phase 345 — Fix F-343-01: edge_step_compacts_dead_roots_after_a_parked_sweep failure

## Diagnosis
`cargo test --lib` reproduced the failure intermittently (first run failed `edge_step_compacts_dead_roots_after_a_parked_sweep` with left=2/right=0; a second run failed `edge_busy_bounded_step_preserves_dead_buffer_for_next_step` with left=2/right=1). Instrumentation showed the extra shared purple root was flushed by the previous test thread's `ThreadPurpleState` TLS destructor *after* that test's `CycleTestLock` guard had released the process-wide `CYCLE_TEST_SERIAL` lock and the next test had already begun. `buffer_purple_root` keeps ordinary writes thread-local; only thread teardown or collection boundaries flush to `SHARED_PURPLE_BUFFER`, so the filesystem-style lock handoff raced the late TLS flush. The dead root behind the parked sweep was in fact compacted (`skipped_dead >= 1`); the assertion saw unrelated roots appearing in the shared queue.

A second review round found two remaining scopes of the same race: `edge_busy_bounded_step_preserves_dead_buffer_for_next_step` still asserted exact global `purple_roots_buffered()` counts, and the handoff guard was `#[cfg(test)]` so integration test binaries could not hold it and still relied on file-local locks without the pre-release flush.

A third review round found that the new handoff tests acquired `CYCLE_COLLECTION` before re-acquiring `CYCLE_TEST_SERIAL` (an ABBA deadlock risk against the canonical serial→collection order) and re-asserted exact global `purple_roots_buffered()` counts. Production builds also exported the test-only guard unconditionally.

A fourth review round found the parked-sweep test still had one pre-test exact global `purple_roots_buffered() == 0` assertion and sibling cycle tests still asserted exact process-wide counts (`== 1`, `== 3`, `== 0`). All exact process-wide assertions in the cycle tests were converted to address-scoped checks, and bounded-buffer checks now measure this thread's private purple buffer instead of the shared handoff queue.

## What changed
| File | Lines | What |
|---|---|---|
| src/value.rs | +247 −34 | `CycleTestLock::drop` flushes this thread's private purple roots to the shared handoff queue before releasing the serial lock; the guard and `cycle_test_lock()` are gated behind `cfg(any(test, feature = "test-support"))` so production builds do not expose them; added three handoff tests and two test-only address-inspection helpers; the parked-sweep, busy-step, and handoff assertions are address-scoped to the specific buffered root instead of asserting global counts; handoff tests release the collection lock before re-acquiring the serial guard, preserving serial→collection order. |
| src/lib.rs | +5 −0 | Re-exports the `#[doc(hidden)]` cycle-test handoff guard only under `cfg(any(test, feature = "test-support"))`. |
| Cargo.toml | +7 −0 | Adds the `test-support` feature and opts dev integration test targets into it via a self dev-dependency, keeping production builds clean. |
| tests/phase_158_purple_roots_test.rs | +9 −11 | Uses the library's process-wide cycle-test guard instead of a file-local mutex so private purple roots flush before the lock is handed to the next test. |
| tests/phase_342_memory_layer2_test.rs | +2 −6 | Uses the same library handoff guard for its exact-count integration assertions. |
| tests/phase_343_memory_layer3_test.rs | +3 −7 | Uses the same library handoff guard for its leak-window tests. |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | +1 −1 | Marked F-343-01 `[RESOLVED by phase-345]` with the root cause and covered test targets. |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_serial_lock_handoff_flushes_private_roots_before_release | singleton / lock handoff flushes root before next holder |
| edge_serial_lock_handoff_flushes_multiple_roots_and_refuses_busy_step | boundary (multiple roots) / busy-step failure assertion (`is_err`) against a second thread that holds the collection lock |
| edge_serial_lock_handoff_preserves_live_self_cycle_reclamation | nesting / live self-cycle survives handoff and is reclaimed from the purple root without a registry entry |

## Edge-case matrix
- empty — N/A: handoff fix does not change empty-buffer semantics; `flush_buffer_to_shared` early-returns on empty and existing empty-sweep tests cover the no-op path.
- singleton — covered by `edge_serial_lock_handoff_flushes_private_roots_before_release`.
- boundary — covered by `edge_serial_lock_handoff_flushes_multiple_roots_and_refuses_busy_step` (two buffered roots).
- out_of_bounds — N/A: no indexing or bounds arithmetic changed.
- type_mismatch — N/A: no value type acceptance or coercion changed.
- numeric_boundary — N/A: no numeric computation changed.
- unicode — N/A: no text handling changed.
- nesting_recursion — covered by `edge_serial_lock_handoff_preserves_live_self_cycle_reclamation` (self-referential cycle).
- duplicate_missing_keys — N/A: no record-key behavior changed.
- malformed_input — N/A: no parsing or input validation changed.
- resource_limit — covered by `edge_serial_lock_handoff_flushes_multiple_roots_and_refuses_busy_step` (busy collector refusal via `try_collect_cycles_step` while a second thread holds the collection lock).

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --all-targets (dispatcher gate) | 5704 passed, 0 failed |
| cargo test --lib | 1204 passed, 0 failed |
| cargo test --test phase_158_purple_roots_test | 5 passed, 0 failed |
| cargo test --test phase_342_memory_layer2_test | 13 passed, 0 failed |
| cargo test --test phase_343_memory_layer3_test | 20 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-345" | PREFLIGHT CLEAN (3 rust tests, 3 edge tests, 1 failure-asserting test) |

## Invariants touched
- None in the language/VM surface. Test-only serial lock now flushes the current thread's purple buffer before releasing `CYCLE_TEST_SERIAL`; production collector semantics and Layer 1–4 memory invariants are unchanged.

## Known gaps / follow-ups
- Cycle-collection tests now assert on their own root addresses or this thread's private buffer rather than exact process-wide `purple_roots_buffered()` totals, so an unrelated thread's teardown flush cannot perturb them. Integration test targets use the shared handoff guard. Non-cycle lib tests that create cycle-capable values without holding the serial lock are outside this phase's scope.
