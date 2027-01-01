# Phase 345 — Fix F-343-01: edge_step_compacts_dead_roots_after_a_parked_sweep failure

## Diagnosis
`cargo test --lib` reproduced the failure intermittently (first run failed `edge_step_compacts_dead_roots_after_a_parked_sweep` with left=2/right=0; a second run failed `edge_busy_bounded_step_preserves_dead_buffer_for_next_step` with left=2/right=1). Instrumentation showed the extra shared purple root was flushed by the previous test thread's `ThreadPurpleState` TLS destructor *after* that test's `CycleTestLock` guard had released the process-wide `CYCLE_TEST_SERIAL` lock and the next test had already begun. `buffer_purple_root` keeps ordinary writes thread-local; only thread teardown or collection boundaries flush to `SHARED_PURPLE_BUFFER`, so the filesystem-style lock handoff raced the late TLS flush. The dead root behind the parked sweep was in fact compacted (`skipped_dead >= 1`); the assertion saw unrelated roots appearing in the shared queue.

A second review round found two remaining scopes of the same race: `edge_busy_bounded_step_preserves_dead_buffer_for_next_step` still asserted exact global `purple_roots_buffered()` counts, and the handoff guard was `#[cfg(test)]` so integration test binaries could not hold it and still relied on file-local locks without the pre-release flush.

A third review round found that the new handoff tests acquired `CYCLE_COLLECTION` before re-acquiring `CYCLE_TEST_SERIAL` (an ABBA deadlock risk against the canonical serial→collection order) and re-asserted exact global `purple_roots_buffered()` counts. Production builds also exported the test-only guard unconditionally.

A fourth review round found the parked-sweep test still had one pre-test exact global `purple_roots_buffered() == 0` assertion and sibling cycle tests still asserted exact process-wide counts (`== 1`, `== 3`, `== 0`). The lib cycle tests were converted to address-scoped checks, and bounded-buffer checks now measure this thread's private purple buffer instead of the shared handoff queue.

A fifth review round found that the integration test binaries still carried exact process-wide `purple_roots_buffered()` assertions because the address helpers were `#[cfg(test)]`-private; the handoff test dropped the collection lock before re-acquiring the serial guard, leaving a zero-lock window in which a foreign collector could pull the freshly handed-off root into its own private buffer; assertions on reclaimed roots inspected freed node addresses; and one busy-step test exercised same-thread `Mutex::try_lock` self-contention. The address helpers are now exported under the `test-support` feature, all remaining exact process-wide assertions in the three integration binaries are converted to address-scoped or thread-local checks, the handoff tests keep the collection lock held across the serial release and drain, reclaimed-root checks use live sentinels (with weak-identity tracking for intentionally dead roots so a freed address can never be reused against the assertion), and busy-step refusals use a genuinely foreign collection-lock holder.

A sixth review round found that the handoff tests dropped the serial guard mid-test without re-acquiring it, and that `CycleTestLock::drop` flushed every guarded test's private buffer into the process-global shared queue at teardown (which could overflow the shared buffer and arm the registry backstop after the test ended), plus one unshared-container assertion still keyed off the raw `inner_address` instead of weak identity. The guard drop now clears (discards) the thread's private purple roots before releasing the serial lock so teardown cannot inject roots into global collector state; the shared-queue handoff itself is exercised synchronously under the still-held serial lock through an explicit `flush_for_handoff()` helper used only by the handoff tests. The handoff tests now keep the serial guard live for their whole body and drain before releasing it, the unshared-container assertions use `purple_buffer_tracks_weak`, and a teardown test pins that guard drop discards private roots without global injection. Two additional boundary tests pin the empty-buffer handoff no-op and FIFO ordering across multiple handed-off roots.

A seventh review round found that `ThreadCycleRegistry::drop` could still publish a staged pending node to the process-global registry after the serial lock released, that two integration assertions had been loosened to one-sided `>=` accounting, and that the guard silently discarded buffered roots without an observable count. Guard drop now also clears the staged pending registry entry and marks any full slot detached while the serial lock is still held, so TLS teardown mutates no process-global collector state; the guard counts discarded private roots, and two tests pin both the observable discard count and that a probe thread's teardown never publishes a registry slot for its staged live node. The `phase_158_purple_roots_test` accounting assertions are restored to exact equality scoped to the test's own buffered roots (with an explicit check that no unrelated root entered the window), and its `test_lock()` doc comment now describes the discard semantics and explicit handoff coverage.

## What changed
| File | Lines | What |
|---|---|---|
| src/value.rs | +710 −114 | `CycleTestLock::drop` clears this thread's private purple roots and staged cycle registry state (and detaches any full slot) before releasing the serial lock so test teardown never injects roots or a registry slot into global collector state or arms the overflow backstop; counts discarded private roots for assertion; an explicit `flush_for_handoff()` helper exercises the shared-queue handoff synchronously under the held serial lock in the handoff tests; the guard and `cycle_test_lock()` are gated behind `cfg(any(test, feature = "test-support"))`; exported the address-inspection helpers (`buffered_purple_addresses`, `purple_root_address`, `thread_purple_roots_buffered`) under the same feature for integration tests; added handoff/teardown/boundary tests and foreign-collection-lock/live-sentinel/registry-probe helpers; handoff tests keep the serial guard live for the whole test and drain the shared queue before releasing it; reclaimed-root checks use live sentinels or weak-identity tracking for intentionally dead roots instead of freed raw addresses, and busy-step refusals use a genuinely foreign lock holder. |
| src/lib.rs | +9 −0 | Re-exports the `#[doc(hidden)]` cycle-test handoff guard and buffer inspection helpers only under `cfg(any(test, feature = "test-support"))`. |
| Cargo.toml | +6 −0 | Adds the `test-support` feature and opts dev integration test targets into it via a self dev-dependency, keeping production builds clean. |
| Cargo.lock | +1 −0 | Records the self dev-dependency for the test-support feature. |
| tests/phase_158_purple_roots_test.rs | +116 −35 | Uses the library's process-wide cycle-test guard instead of a file-local mutex; asserts exact root accounting scoped to each test's own buffered roots with a no-foreign-roots precondition, keeps a live shared-queue sentinel, and documents the guard's discard semantics. |
| tests/phase_342_memory_layer2_test.rs | +50 −15 | Uses the same library handoff guard and converts its exact-count assertions to address-scoped/thread-local checks with a live sentinel. |
| tests/phase_343_memory_layer3_test.rs | +16 −17 | Uses the same library handoff guard and converts its purple-buffer assertions to address-scoped/thread-local checks. |
| phases/phase-345/REPORT.md | +73 −0 | Documents the diagnosis, changes, added tests, edge-case matrix, gates and residuals for phase 345. |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | +1 −1 | Marked F-343-01 `[RESOLVED by phase-345]` with the root cause and covered test targets. |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_serial_lock_handoff_flushes_private_roots_before_release | singleton / lock handoff flushes root synchronously before next holder |
| edge_serial_lock_handoff_flushes_multiple_roots_and_refuses_busy_step | boundary (multiple roots) / busy-step failure assertion (`is_err`) against a second thread that holds the collection lock |
| edge_serial_lock_handoff_preserves_live_self_cycle_reclamation | nesting / live self-cycle survives handoff and is reclaimed from the purple root without a registry entry |
| edge_serial_lock_drop_discards_private_roots_without_global_injection | resource/state / guard teardown clears private roots without injecting them into the shared queue |
| edge_serial_lock_handoff_flushes_empty_private_buffer_as_noop | empty / flushing an empty private purple buffer reports no movement and leaves the buffer empty |
| edge_serial_lock_handoff_preserves_fifo_order_across_roots | ordering boundary / multiple handed-off roots retain their FIFO order in the shared queue |
| edge_serial_lock_drop_counts_discarded_private_roots | resource/state / guard drop reports the exact count of discarded private roots |
| edge_serial_lock_drop_suppresses_staged_registry_publication_on_thread_exit | thread teardown boundary / a live staged pending node is never published as a registry slot after guard drop |

## Edge-case matrix
- empty — covered by `edge_serial_lock_handoff_flushes_empty_private_buffer_as_noop`.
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
| cargo test --all-targets (dispatcher gate) | deferred to CI (local speed discipline) |
| cargo test --lib | 1209 passed, 0 failed |
| cargo test --test phase_158_purple_roots_test | 5 passed, 0 failed |
| cargo test --test phase_342_memory_layer2_test | 13 passed, 0 failed |
| cargo test --test phase_343_memory_layer3_test | 20 passed, 0 failed |
| RBOPS_PREFLIGHT=1 RBOPS_BASE_REF=origin/main ../rbops/verify.sh "phase-345" | PREFLIGHT CLEAN (8 rust tests, 8 edge tests, 1 failure-asserting test) |

## Invariants touched
- None in the language/VM surface. Test-only `CycleTestLock::drop` now clears the current thread's private purple buffer and staged cycle registry (and marks a full registry slot detached) before releasing `CYCLE_TEST_SERIAL`, while handoff tests flush explicitly under the held lock; production collector semantics and Layer 1–4 memory invariants are unchanged.

## Known gaps / follow-ups
- Cycle-collection tests in `src/value.rs` and the three integration binaries (`phase_158`, `phase_342`, `phase_343`) now assert on live root addresses, live sentinel addresses, exact weak identity for intentionally dead roots, or exact accounting scoped to each test's own buffered roots rather than process-wide totals another thread could perturb; all three integration binaries use the shared handoff guard, and guarded test teardown clears both purple roots and staged registry entries under the serial lock.
- Non-cycle lib tests that create cycle-capable values without holding the serial lock remain outside this phase's scope; unguarded child threads still use the production thread-exit handoff path (covered by the child-thread sentinel and thread-exit tests), while the integration assertions now run only guarded roots.
