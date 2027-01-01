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
| tests/phase_343_memory_layer3_test.rs | +113 | Resumed work: added empty/unicode/nested weak boundary coverage on both engines, nested weak-misuse failure assertions, and a four-thread cycle creation/collection stress test under `LeakVerification`. |
| tests/doc_blocks_runs.txt | +17 −17 | Rebased SPEC.md block line keys after the new Weak references section shifted every following block by 17 lines. |
| tests/doc_blocks_known_fail.txt | +1 −1 | Rebased the shifted SPEC.md known-fail block key. |
| tests/doc_blocks_fragments.txt | +3 −3 | Rebased shifted SPEC.md fragment keys and classified the new SPEC.md weak-reference block as a fragment (its `record` sample is prose-introduced and unbound). |
| SPEC.md | +17 | Documented `weak`, `upgrade`, and `is_alive` semantics and failure behavior. |
| README.md | +14 | Documented the weak-reference builtins in the standard-library reference. |
| NATIVE.md | +2 −2 | Updated both stale `ValueKind` variant-count references to fourteen. |
| phases/phase-343/REPORT.md | new | This report. |
| src/value.rs | +145 −4 | Resumed work: fixed the mutation journal reader to wait for an in-flight writer's sequence publication instead of declaring the journal truncated as soon as it observed a reserved generation whose ring slot had not yet been stored; added deterministic in-flight publication, published-entry burst, and concurrent-unrelated-mutation collection regression tests. |
| SURVEY.md | +3 −3 | Reconciled the builtin count with the new `weak`, `upgrade`, and `is_alive` registry entries (196 to 199) and re-anchored the builtin table, closing entry, and `regex_builtin` citations to their current `src/stdlib.rs` lines. |
| tests/phase_343_memory_layer3_test.rs | +155 | Resumed work: added weak handles stored in records/lists, `using` cleanup on `skip` and nested caught errors, failure assertions for upgraded strong values passed to weak builtins, and empty-text/singleton-container weak boundary tests. |
| src/value.rs | +37 −4 | Review round 1: documented the exclusive-writer exception on `WeakValue`; bounded the mutation-journal publication wait to 1,024 attempts with a 1 ms sleep every 8 attempts so a descheduled writer cannot stall a collector or hot-spin; changed `Weak` `Display` to `weak(yes)`/`weak(no)` and truthiness to alive-only; added the bounded-spin regression test. |
| src/runtime.rs | +43 −7 | Review round 1: `json_stringify` now refuses a weak reference (both live and dead) instead of serializing its liveness; the `weak` builtin now accepts exactly the documented heap kinds and rejects builtins and weak handles with a clean error naming `weak`; added the live/dead JSON refusal unit test. |
| SPEC.md | +6 | Review round 1: documented refused weak targets, the exclusive-writer `upgrade`/`is_alive` window, and alive/dead truthiness for weak references. |
| tests/doc_blocks_runs.txt, tests/doc_blocks_fragments.txt, tests/doc_blocks_known_fail.txt | +6-line key rebase | Rebased SPEC.md block line keys after the six added weak-documentation lines. |
| tests/phase_343_memory_layer3_test.rs | +121 | Review round 1: added weak-of-weak and builtin-target refusal cases plus leaf-kinds/function weak lifecycle and weak display/truthiness/JSON-failure tests on both engines. |

## Tests added
| Test | Edge class covered |
|---|---|
| tests/phase_343_memory_layer3_test.rs::edge_weak_upgrade_and_is_alive_work_on_both_engines | Both engines: live/dead weak lifecycle, upgrade to strong value, `type_of(weak)`, identity equality, `upgrade` of dead weak answers `nothing` |
| tests/phase_343_memory_layer3_test.rs::failure_weak_builtins_reject_wrong_arity_and_type | Failure assertion: 0/1/2 arguments, inline scalar target (`number`/`nothing`/`yes`), and non-weak arguments to `upgrade`/`is_alive` produce clean runtime errors naming the builtin on both engines |
| tests/phase_343_memory_layer3_test.rs::edge_weak_breaks_parent_child_cycles_and_cyclic_graphs_leak_zero | Cycles/resource: weak child-to-parent back-edge frees the parent as soon as the strong owner drops; live upgrade keeps the target alive; strong record, closure-record, and object cycles still reclaim; `LeakVerification` reports zero net nodes/indirect entries/detached registry slots |
| tests/phase_343_memory_layer3_test.rs::edge_using_closes_lifo_early_return_loop_break_and_error_with_zero_leaks | Resource/unwind: nested `using` closes inner before outer, early `give back` and loop `break` close exactly once, a runtime error inside `using` still closes, and both engines leave the leak verifier clean |
| tests/phase_343_memory_layer3_test.rs::edge_cross_thread_channel_weak_transfer_and_cycle_handoff_leak_zero | Concurrency/resource: producer/consumer channel transfer of a `weak` payload plus host promotion of a self-cycle across a worker thread reclaims with zero net nodes/indirect entries/detached slots on both engines and host handoff |
| tests/phase_343_memory_layer3_test.rs::edge_purple_roots_stay_private_to_their_thread_until_collection | Concurrency/isolation: a mutation buffers a purple root on the owning thread, a fresh thread observes zero, and explicit collection drains the private buffer |
| tests/phase_343_memory_layer3_test.rs::edge_weak_empty_nested_text_and_identity_boundaries | Empty/unicode/nesting: empty list weak alive and upgrade length 0, unicode text target identity, nested record/list target indexing on both engines, and cloned weak aliases never keep an empty list alive |
| tests/phase_343_memory_layer3_test.rs::failure_nested_weak_calls_reject_misuse_on_both_engines | Failure assertion: nested `upgrade(is_alive(...))` and `is_alive(upgrade(...))`, duplicate arguments, and scalar expressions produce clean runtime errors naming the builtin on both engines |
| tests/phase_343_memory_layer3_test.rs::edge_parallel_threads_create_and_collect_cycles_without_global_registry | Concurrency/resource: four threads concurrently build and collect 400 self-cyclic records without deadlock and `LeakVerification` reports zero net nodes, indirect entries, and detached registry slots |
| src/value.rs::cycle_registry_tests::edge_promoting_thread_registry_does_not_block_on_collector_registry_lock | Concurrency/non-blocking: normal cycle-capable writes on a worker thread finish within 2 seconds while the collector holds the global registry lock, then the graph collects cleanly |
| src/value.rs::cycle_registry_tests::edge_mutation_journal_waits_for_an_in_flight_writer_instead_of_truncating | Concurrency/journal: a reserved-but-unpublished mutation generation blocks the reader until published instead of falsely reporting truncation, then returns the entry |
| src/value.rs::cycle_registry_tests::edge_mutation_journal_returns_every_published_entry | Journal/boundary: a small burst of published mutations is returned in full without truncation and advances the newest generation |
| src/value.rs::cycle_registry_tests::edge_collection_reclaims_cycle_across_concurrent_unrelated_mutations | Concurrency/resource: explicit collection reclaims an over-budget cycle while another thread records up to 3,000 unrelated mutations, leaving no purple roots behind |
| tests/phase_343_memory_layer3_test.rs::edge_weak_stored_in_record_and_list_does_not_retain_target | Nesting/resource: weak handles copied inside record and list containers do not keep their target alive on both engines, and host cleanup is leak-verifier clean |
| tests/phase_343_memory_layer3_test.rs::edge_using_closes_on_skip_and_nested_error_paths | Resource/unwind: `using` closes exactly once on loop `skip` and on a caught nested error before the outer resource closes, on both engines |
| tests/phase_343_memory_layer3_test.rs::failure_weak_upgraded_values_are_not_accepted_as_weak_handles | Failure assertion: strong values returned by `upgrade` are rejected with clean runtime errors naming `upgrade`/`is_alive` when passed back to weak builtins on both engines |
| tests/phase_343_memory_layer3_test.rs::edge_weak_empty_text_and_singleton_containers | Empty/boundary: empty text and singleton list weak targets upgrade cleanly and become dead after the last strong owner drops on both engines |
| tests/phase_343_memory_layer3_test.rs::edge_weak_leaf_and_function_targets_stay_alive_until_last_owner_drops | Leaf/function targets: `date`, `duration`, `decimal`, `bigint`, and `function` weak targets stay alive, upgrade to equal values or a callable function, and become dead after the last strong owner drops on both engines |
| tests/phase_343_memory_layer3_test.rs::edge_weak_display_truthiness_and_json_failure_on_both_engines | Display/coercion: weak `say`/`to_text` prints `weak(yes)`/`weak(no)`, live weak is truthy and dead weak falsy, and `json.stringify` refuses both live and dead weaks on both engines |
| tests/phase_343_memory_layer3_test.rs::failure_weak_builtins_reject_wrong_arity_and_type (extended) | Failure assertion: `weak(weak(target))` and `weak(to_text)` are clean runtime errors naming `weak` on both engines |
| src/runtime.rs::tests::edge_json_refuses_a_weak_reference_while_live_and_after_the_target_drops | JSON refusal: live and dead weak host values both return an error naming the weak value |
| src/value.rs::cycle_registry_tests::edge_mutation_journal_reader_gives_up_after_bounded_spin | Resource bound: a reserved-but-unpublished journal generation makes the reader return a truncated journal promptly instead of spinning indefinitely |

## Edge-case matrix
- empty — covered: empty list and empty text weak targets upgrade with length 0, no buffered purple roots remain after collection and a fresh thread sees zero; `weak()` with no argument fails cleanly.
- singleton — covered: single weak handle lifecycle, single `using` resource close, single parent/child weak edge, singleton-list weak target, and cloned weak aliases of one target.
- boundary — covered: `weak` rejects every inline scalar boundary (`nothing`, number, `yes`/`no`); wrong arity 0 and 2 rejected; `upgrade` of dead weak returns `nothing`; weak handles survive round trips through record and list containers.
- out_of_bounds — N/A: no indexing or slicing changes in this phase; handled by existing suite.
- type_mismatch — covered: `weak(1)`, `weak(nothing)`, `weak(yes)`, `upgrade(1)`, `upgrade("not a weak")`, `is_alive(1)`, `is_alive("not a weak")`, nested non-weak results passed to `upgrade`/`is_alive`, and strong values returned by `upgrade` passed back to weak builtins are clean runtime errors naming the builtin.
- numeric_boundary — N/A: weak references and the collector do not change numeric conversion, equality, or arithmetic; numbers are explicitly rejected as inline `weak` targets.
- unicode — covered: a weak reference to a unicode text target (`"héllo ☃"`) stays alive and upgrades to an equal text on both engines.
- nesting_recursion — covered: parent/child cycle, closure-captured record cycle, object self-cycle, nested record/list weak targets, and cross-thread self-cycle graphs all reclaim without recursion or leaks.
- duplicate_missing_keys — N/A: no record field lookup/storage changes; cyclic record construction exercises existing field insertion.
- malformed_input — covered: malformed weak builtin arity/types and nested misuse fail cleanly on both engines; runtime error during `using` still runs cleanup.
- resource_limit — covered: leak verifier asserts zero net nodes, indirect entries, and detached registry slots across cyclic graphs, `using`, channel/thread transfers, host handoff, and four-thread parallel cycle stress.
- concurrency — covered: private purple buffer isolation across threads, cross-thread channel weak transfer, cross-thread cycle handoff, four-thread parallel cycle creation/collection, and non-blocking promotion while the collector holds the registry lock; lock-free publication and mutation rings conservatively detect races.
- deterministic cleanup — covered: `using` LIFO order, early return, loop break, loop `skip`, caught nested error, and uncaught error paths all close exactly once on both engines.

## Gates
| Gate | Result |
|---|---|
| cargo test --lib | 1199 passed, 0 failed, 0 ignored |
| cargo test --test phase_343_memory_layer3_test | 15 passed, 0 failed, 0 ignored |
| cargo test --test doc_blocks_test | 30 passed, 0 failed, 0 ignored |
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass (0 warnings) |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-343" | PREFLIGHT CLEAN: manifest, report, diff hygiene, and test-policy checks pass (only the expected report-honesty WARN from the pipeline's pre-harvest REPORT snapshot) |

## Invariants touched
- `Value` remains 8-byte NaN-boxed `Value(u64, PhantomData<HeapRc<CycleCell>>)`; `ValueKind` gains a `Weak` variant, but existing variants, public API, grammar, and `.rbl`/`.rb` source extension are unchanged.
- A `Weak` handle keeps only the allocation header alive and never keeps the target payload strongly owned; it is a leaf for cycle traversal, so weak edges break parent/child cycles by construction.
- `upgrade(w)` only returns a strong value while the target is live and returns `nothing` once dead; `is_alive(w)` reports strong liveness without upgrading. While an internal exclusive write guard holds the target, `upgrade(w)` answers `nothing` even though `is_alive(w)` may still answer `yes`; the two agree again once the guard drops.
- A weak reference is truthy while its target is alive and falsy once the last strong owner drops; JSON serialization refuses a weak reference as an unserializable value rather than emitting a liveness-dependent boolean or `null`.
- Ordinary value mutation no longer acquires the global registry, purple-buffer, or mutation-log mutexes; collector/leak-snapshot boundaries serialize and drain published registries and thread-exit/deferred purple roots.
- Existing cycle collector reclamation, leak verifier accounting, `using` cleanup semantics, and Send-boundary promotion remain intact.

## Known gaps / follow-ups
- No language-level `defer` keyword exists and none was added; deterministic scope cleanup is provided by the existing `using` construct plus `close` method and was verified under the Layer 1 leak verifier.
- The lock-free mutation ring waits up to a bounded 1,024 publication attempts (sleeping 1 ms every 8 attempts, about 128 ms worst case) for an in-flight writer to publish its slot instead of treating the reservation as truncation; only a genuine wrap/overwrite or a descheduled writer past that bound conservatively reports truncation and keeps the snapshot alive, so collection never depends on another thread's scheduling.
- `HeapWeak::upgrade` intentionally returns `None` without spinning while an exclusive writer guard is held; that exclusive-writer window is documented in SPEC.md alongside `is_alive` so a program sees `nothing` from `upgrade` until the writer releases while `is_alive` may still answer `yes`.
- Full `cargo test --all-targets` remains deferred to CI per AGENTS.md local execution discipline.

Status: DONE
