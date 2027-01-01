# Phase 343 — MEM-001 Layer 3: Per-Thread Trial-Deletion Collection, First-Class Weak References, and Deterministic Scope Cleanup

## What changed
| File | Lines | What |
|---|---|---|
| src/value.rs | +423 −87 | Added first-class `WeakValue` / `ValueKind::Weak` backed by `HeapWeak<CycleCell>`, with `is_alive`, `upgrade`, `ptr_eq`, `target_address`, clone/debug, public `Value::Weak` and `Value::downgrade`, leaf/non-cycle-edge handling, target-identity equality, kind/display/truthiness/type-name handling, and send-boundary promotion of the weak target graph. Replaced the ordinary-path global `CYCLE_REGISTRIES` lock acquisition with a lock-free `PUBLISHED_REGISTRY_SLOTS` CAS publication stack drained only by collectors/leak snapshots; `RegistrySlot::with_nodes` stages the pending node before publication. Replaced the global `MUTATION_LOG` mutex with a bounded lock-free sequence/address ring (`MUTATION_RING_SEQ`/`MUTATION_RING_ADDR`) that conservatively reports truncation on races, moved the purple-root buffer to a thread-local `ThreadPurpleState` with a shared handoff queue only for thread exit/deferred collector work, and kept mutation/registration on the private path. Added a lock-free promotion regression test. |
| src/runtime.rs | +81 −3 | Implemented `weak`, `upgrade`, and `is_alive` builtin dispatch with clean arity/type errors naming the builtin; rejected inline scalars in `weak`; added weak hashing, JSON output, and mixed-kind tag array sizing for the new variant. |
| src/stdlib.rs | +17 | Registered `weak`, `upgrade`, and `is_alive` in the builtin map, `BUILTIN_NAMES`, and `BUILTIN_SIGNATURES`. |
| src/lib.rs | +1 −1 | Re-exported `WeakValue` at crate root. |
| src/channel.rs | +3 | Accounted for `ValueKind::Weak` in channel value-size measurement; weak transfer promotes its target at the send boundary. |
| src/repl/weight.rs | +1 | Accounted for `ValueKind::Weak` in REPL value-weight measurement. |
| src/testing/runner.rs | +1 | Accounted for `ValueKind::Weak` in assertion type classification. |
| src/capability.rs | +3 | Added the three new builtins to the pure-builtin capability test list. |
| src/bytecode/format.rs | +6 −6 | Updated the documented `ValueKind` variant-count assertion from thirteen to fourteen variants. |
| tests/common/vm.rs | +1 | Added the `ValueKind::Weak` arm to the shared test harness typed-value formatting match. |
| tests/stdlib_module_docs_test.rs | +11 | Added runnable documentation rows for `weak`, `upgrade`, and `is_alive` to the registered-builtin reachability test. |
| tests/phase_343_memory_layer3_test.rs | +483 (new) | Six integration tests covering weak references on both engines, malformed builtin calls, weak cycle breaking and zero-leak cyclic cleanup, deterministic `using` LIFO/early-return/loop-break/error cleanup under `LeakVerification`, cross-thread channel weak transfer and cycle handoff zero leaks, and per-thread private purple buffers. |
| SPEC.md | +17 | Documented `weak`, `upgrade`, and `is_alive` semantics and failure behavior. |
| README.md | +14 | Documented the weak-reference builtins in the standard-library reference. |
| NATIVE.md | +2 −2 | Updated both stale `ValueKind` variant-count references to fourteen. |
| phases/phase-343/REPORT.md | new | This report. |

## Tests added
| Test | Edge class covered |
|---|---|
| tests/phase_343_memory_layer3_test.rs::edge_weak_upgrade_and_is_alive_work_on_both_engines | Both engines: live/dead weak lifecycle, upgrade to strong value, `type_of(weak)`, identity equality, `upgrade` of dead weak answers `nothing` |
| tests/phase_343_memory_layer3_test.rs::failure_weak_builtins_reject_wrong_arity_and_type | Failure assertion: 0/1/2 arguments, inline scalar target (`number`/`nothing`/`yes`), and non-weak arguments to `upgrade`/`is_alive` produce clean runtime errors naming the builtin on both engines |
| tests/phase_343_memory_layer3_test.rs::edge_weak_breaks_parent_child_cycles_and_cyclic_graphs_leak_zero | Cycles/resource: weak child-to-parent back-edge frees the parent as soon as the strong owner drops; live upgrade keeps the target alive; strong record, closure-record, and object cycles still reclaim; `LeakVerification` reports zero net nodes/indirect entries/detached registry slots |
| tests/phase_343_memory_layer3_test.rs::edge_using_closes_lifo_early_return_loop_break_and_error_with_zero_leaks | Resource/unwind: nested `using` closes inner before outer, early `give back` and loop `break` close exactly once, a runtime error inside `using` still closes, and both engines leave the leak verifier clean |
| tests/phase_343_memory_layer3_test.rs::edge_cross_thread_channel_weak_transfer_and_cycle_handoff_leak_zero | Concurrency/resource: producer/consumer channel transfer of a `weak` payload plus host promotion of a self-cycle across a worker thread reclaims with zero net nodes/indirect entries/detached slots on both engines and host handoff |
| tests/phase_343_memory_layer3_test.rs::edge_purple_roots_stay_private_to_their_thread_until_collection | Concurrency/isolation: a mutation buffers a purple root on the owning thread, a fresh thread observes zero, and explicit collection drains the private buffer |
| src/value.rs::cycle_registry_tests::edge_promoting_thread_registry_does_not_block_on_collector_registry_lock | Concurrency/non-blocking: normal cycle-capable writes on a worker thread finish within 2 seconds while the collector holds the global registry lock, then the graph collects cleanly |

## Edge-case matrix
- empty — covered: no buffered purple roots after collection and a fresh thread sees zero; `weak()` with no argument fails cleanly.
- singleton — covered: single weak handle lifecycle, single `using` resource close, single parent/child weak edge.
- boundary — covered: `weak` rejects every inline scalar boundary (`nothing`, number, `yes`/`no`); wrong arity 0 and 2 rejected; `upgrade` of dead weak returns `nothing`.
- out_of_bounds — N/A: no indexing or slicing changes in this phase; handled by existing suite.
- type_mismatch — covered: `weak(1)`, `weak(nothing)`, `weak(yes)`, `upgrade(1)`, `upgrade("not a weak")`, `is_alive(1)`, `is_alive("not a weak")` are clean runtime errors naming the builtin.
- numeric_boundary — N/A: weak references and the collector do not change numeric conversion, equality, or arithmetic; numbers are explicitly rejected as inline `weak` targets.
- unicode — N/A: no new text parsing or encoding surface; weak target identity is allocation-based, and existing text/unicode tests are unchanged.
- nesting_recursion — covered: parent/child cycle, closure-captured record cycle, object self-cycle, and cross-thread self-cycle graphs all reclaim without recursion or leaks.
- duplicate_missing_keys — N/A: no record field lookup/storage changes; cyclic record construction exercises existing field insertion.
- malformed_input — covered: malformed weak builtin arity/types fail cleanly on both engines; runtime error during `using` still runs cleanup.
- resource_limit — covered: leak verifier asserts zero net nodes, indirect entries, and detached registry slots across cyclic graphs, `using`, channel/thread transfers, and host handoff.
- concurrency — covered: private purple buffer isolation across threads, cross-thread channel weak transfer, cross-thread cycle handoff, and non-blocking promotion while the collector holds the registry lock; lock-free publication and mutation rings conservatively detect races.
- deterministic cleanup — covered: `using` LIFO order, early return, loop break, and error path all close exactly once on both engines.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass (0 warnings) |
| cargo test --lib | 1194 passed, 0 failed, 0 ignored |
| cargo test --test phase_343_memory_layer3_test | 6 passed, 0 failed |
| targeted regression suites | capability_test 19 passed; phase_153_cycle_collector_test 31 passed; phase_158_purple_roots_test 5 passed; phase_181_using_test 24 passed; phase_341_leak_verifier_test 20 passed; phase_342_memory_layer2_test 13 passed; stdlib_module_docs_test 90 passed; stdlib_module_names_test 24 passed; stdlib_modules_test 136 passed; stdlib_signature_docs_test 15 passed; 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-343" | PREFLIGHT CLEAN (exit 0) |

## Invariants touched
- `Value` remains 8-byte NaN-boxed `Value(u64, PhantomData<HeapRc<CycleCell>>)`; `ValueKind` gains a `Weak` variant, but existing variants, public API, grammar, and `.rbl`/`.rb` source extension are unchanged.
- A `Weak` handle keeps only the allocation header alive and never keeps the target payload strongly owned; it is a leaf for cycle traversal, so weak edges break parent/child cycles by construction.
- `upgrade(w)` only returns a strong value while the target is live and returns `nothing` once dead; `is_alive(w)` reports strong liveness without upgrading.
- Ordinary value mutation no longer acquires the global registry, purple-buffer, or mutation-log mutexes; collector/leak-snapshot boundaries serialize and drain published registries and thread-exit/deferred purple roots.
- Existing cycle collector reclamation, leak verifier accounting, `using` cleanup semantics, and Send-boundary promotion remain intact.

## Known gaps / follow-ups
- No language-level `defer` keyword exists and none was added; deterministic scope cleanup is provided by the existing `using` construct plus `close` method and was verified under the Layer 1 leak verifier.
- The lock-free mutation ring and published-registry stack conservatively report truncation/keep snapshots when a concurrent overwrite or unreadable slot is observed; this trades a rare extra sweep for never dropping a live candidate.
- `HeapWeak::upgrade` intentionally returns `None` without spinning while an exclusive writer guard is held; a program calling `upgrade` concurrently with an internal in-place transform observes `nothing` until the writer releases, matching the Layer 2 weak-upgrade contract.
- Full `cargo test --all-targets` remains deferred to CI per AGENTS.md local execution discipline.

Status: DONE
