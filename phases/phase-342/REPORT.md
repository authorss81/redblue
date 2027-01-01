# Phase 342 — MEM-001 Layer 2: Thread-Local Non-Atomic Rc, Send-Boundary Isolation, and Perceus Reuse (FBIP)

## What changed
| File | Lines | What |
|---|---|---|
| src/intrusive.rs | +1361 −63 | Biased two-counter `RcHeader` (`local_count` single-writer by owner thread with plain load/store fast path; signed `shared_delta` for shared/foreign handles) packed with a 32-bit owner state word (`SHARED`/`WRITER`/`DETACHED`/`CLAIMED`/`GATE` plus 27-bit thread token), explicit `writer_token` for same-thread guarded clone/drop, and per-allocation `cycle_registered` marker. The local clone/drop steady-state path has no fence and no atomic RMW; only the last local drop takes the gate, whose Acquire/Release CAS publishes the decrement and elects one destroyer against promotion/shared releases/weak upgrades. `Shared::try_get_mut`/`make_mut` atomically establish uniqueness under the exclusive write lock and inspect `weak_ref_count() == 1` while locked. `SharedWeak::upgrade`/`HeapWeak::upgrade` fail immediately (return `None`) while `WRITER_BIT`/`DETACHED_BIT`/`CLAIMED_BIT` is active instead of spinning, including on the lock-holding thread. Diagnostic `shared_rc_atomic_operations` / `rc_promotion_operations` / `local_rc_fast_path_operations` counters. |
| src/value.rs | +1002 −177 | `Value::promote_for_send` iterative graph promotion (record/object/list/function scopes and caches, cycle-safe and idempotent, including real self/mutual cycles; `CapturedScope` storage is std `Arc<IndexMap<String, Value>>`, so only child values need promotion), Perceus/FBIP unique-owner in-place helpers (`take_unique_list_items`, `put_unique_list_items`, `with_unique_kind_mut`) guarded by RAII exclusive write locks, with list-transform shell nodes marked `DETACHED` for the whole take/transform/restore window so concurrent weak upgrades observe `None` rather than an empty placeholder. Cycle registration deduplicates one weak registry entry per live allocation via `cycle_registered`; repeated writes still buffer the purple root/arm a candidate through the deduplicating purple buffer and bounded mutation log. `Value::append`/`set_index`/`set_index_at`/`into_mapped`/`into_filtered`/`set_field`/`append_text`/`try_concat_text`, list/record/object/text copy-on-write on shared handles, and `SharedBorrowError` propagation on failed exclusive borrows. |
| src/channel.rs | +31 | Promote the complete value graph at the channel send boundary only after validation succeeds, plus a rejected-send fast-path regression test |
| src/parallel.rs | +52 | Promote `parallel.run` task closures and collection-call input graphs only after all type, arity and capacity validation succeeds; regression test ensures rejected calls leave inputs local |
| src/bytecode/vm.rs | +185 −39 | Consuming unique-receiver `map`/`filter` reuse in the bytecode VM, plus fallible `record_list_answer` returning `Result<()>` with `checked_sub(1)`, bounds/current-item validation, propagated `set_index` failures, and `write` advancing only after a successful retain/write |
| src/interpreter.rs | +59 −60 | Consuming unique-receiver `map`/`filter` reuse in the tree-walking interpreter, preserving copy-on-write for shared receivers |
| src/runtime.rs | +8 −4 | Text `+` reuses a unique left text via `Value::try_concat_text` before falling back to `SmallString::concat`; owned list builtins use the unique-owner reuse helpers |
| tests/phase_342_memory_layer2_test.rs | +1274 | 13 integration tests covering zero shared atomic RMW on local heap clone/drop, recursive Send-boundary promotion, self/mutual cycle promotion idempotence/reachability/reclamation, cross-thread channel/parallel leak verification, unique-owner List/Record/Object/Text reuse, zero-extra-allocation paths with counting allocator, weak/shared header promotion semantics, language-level consuming map/filter reuse on both engines, explicit collection buffering, and explicit type/bounds failure diagnostics |
| docs/PERFORMANCE_HISTORY.md | +94 | Same-machine v0.59.1 vs current release benchmark table, hardware profile, deterministic RC/allocation evidence, and re-measured focused heap-clone benchmark + x86_64 disassembly audit |
| phases/phase-342/REPORT.md | new | This report |

## Review findings resolved
- [BLOCKER] `Shared::try_get_mut`/`make_mut` now acquire the exclusive write lock first and check `weak_ref_count() == 1` while locked, then release the lock only after the atomic uniqueness decision.
- [BLOCKER] Local fast path has no per-op atomic RMW or fence: `Shared` clone/drop in steady state uses plain load/store on `local_count` and TLS counters; only the last local drop enters the gate. Re-measured on current host: 23.582 ms current vs 60.586 ms v0.59.1 (0.389×), with objdump confirmation that the local clone/drop blocks contain no `lock`/`cmpxchg`/fence.
- [MAJOR] `with_unique_kind_mut`/`put_unique_list_items` cycle registration deduplicates one weak registry entry per allocation (`cycle_registered`), while purple-root buffering stays address-deduplicated and mutation log bounded; 10,000 record writes and 500 list transforms assert bounded registry/purple-buffer growth.
- [MAJOR] `take_unique_list_items` sets `OWNER_DETACHED_BIT` while holding the exclusive lock and keeps it set until `put_unique_list_items` restores the list under a re-acquired lock; weak upgrade returns `None` for the entire transform and error paths clear detached state and unlock.
- [MAJOR] `SharedWeak::upgrade`/`HeapWeak::upgrade` detect `WRITER_BIT`/`DETACHED_BIT`/`CLAIMED_BIT` before the gate and return `None` immediately, with same-thread, cross-thread, and guarded-clone/drop tests.
- [MAJOR] Integration test constructs actual self-referential and two-node mutual cycles via `force_insert_field`, then asserts cycle-safe `promote_for_send`, reachability, second-pass idempotence, preserved `heap_identity`, and collection after the outside bindings drop.

## Tests added
| Test | Edge class covered |
|---|---|
| src/channel.rs::tests::edge_rejected_channel_send_leaves_local_value_unpromoted | failure/rejection: a closed-channel send fails without promoting the sender's local value graph |
| src/intrusive.rs::tests::edge_local_section_unwind_clears_inflight_flag | unwind/resource: a panic inside a local section leaves no wedged state and promotion proceeds |
| src/intrusive.rs::tests::edge_promotion_races_local_count_updates_without_losing_references | concurrency: promotion racing local add_ref/release_ref never loses a count update |
| src/intrusive.rs::tests::edge_local_weak_release_saturates_instead_of_panicking | boundary: weak release saturates at zero instead of underflowing |
| src/intrusive.rs::tests::edge_weak_upgrade_returns_none_while_exclusive_guard_is_held | concurrency/guard: HeapWeak upgrade returns None while the same thread holds the exclusive guard; guarded clone/drop does not deadlock and upgrade recovers after guard drop |
| src/intrusive.rs::tests::edge_shared_weak_upgrade_returns_none_while_exclusive_guard_is_held | concurrency/guard: SharedWeak upgrade returns None under the exclusive guard, guarded clone/drop preserves count, and upgrade succeeds after release |
| src/intrusive.rs::tests::edge_cross_thread_weak_upgrade_returns_none_while_guard_is_held | concurrency: another thread's weak upgrade fails immediately while the writer holds the guard |
| src/intrusive.rs::tests::edge_cross_thread_release_with_signed_shared_delta_preserves_count | concurrency/boundary: cross-thread moved handles and signed shared-delta releases preserve totals |
| src/parallel.rs::tests::edge_rejected_parallel_calls_leave_inputs_on_local_fast_path | failure/rejection: rejected `parallel.run`/`parallel.map` calls leave inputs local and unpromoted |
| src/value.rs::representation_invariants_tests::edge_unique_mutation_unwind_releases_exclusive_write_lock | unwind/resource: a panic in `with_unique_kind_mut` clears `WRITER_BIT` so weak upgrades and later in-place writes do not hang |
| src/value.rs::representation_invariants_tests::edge_list_take_put_detaches_shell_until_restore | concurrency/transform state: shell stays detached across take/put so local and cross-thread weak upgrades return None until restore |
| src/value.rs::cycle_registry_tests::edge_repeated_unique_mutations_keep_registry_and_purple_buffer_bounded | resource_limit: 10,000 unique record writes and 500 unique list transforms keep one registry weak handle per node and bounded purple buffer/mutation log |
| tests/phase_342_memory_layer2_test.rs::edge_local_heap_clone_and_drop_perform_zero_shared_atomic_operations | single-thread heap clone/drop performs **0** `shared_rc_atomic_operations` and **0** promotions while `local_rc_fast_path_operations` advances; positive control proves a promoted handle increments the shared counter |
| tests/phase_342_memory_layer2_test.rs::edge_send_boundary_promotes_entire_nested_graph_and_is_idempotent | nesting_recursion: nested list/record/object graph promotion, idempotent second pass, worker copy-on-write isolation |
| tests/phase_342_memory_layer2_test.rs::edge_promote_for_send_handles_self_and_mutual_cycles_idempotently | nesting_recursion/cycles: real self-cycle and two-node mutual cycle survive promotion with identity/reachability, second pass is a no-op, and unreachable promoted cycles are collected |
| tests/phase_342_memory_layer2_test.rs::edge_cross_thread_channel_and_parallel_stress_has_zero_leaks | concurrency/resource: both walker and bytecode engines run channel producer/consumer + `parallel.run`, plus 64 rounds of shared alias/COW/map/text stress; `LeakVerification` reports 0 net nodes, 0 indirect entries, 0 detached slots |
| tests/phase_342_memory_layer2_test.rs::edge_perceus_list_transforms_reuse_unique_node_and_preserve_cow | empty/singleton/boundary: unique `into_mapped`, `into_filtered`, `append`, `set_index` keep heap identity; shared aliases copy on write and preserve the original |
| tests/phase_342_memory_layer2_test.rs::edge_perceus_record_object_and_text_reuse_preserve_cow | unicode/empty/duplicate_missing_keys: unique record/object existing-field updates and missing-field inserts keep node identity; shared aliases copy on write; text append/concat keep node identity for long, short, empty, escaped, emoji/CJK/RTL/combining text and reject shared in-place concat |
| tests/phase_342_memory_layer2_test.rs::edge_perceus_unique_operations_perform_zero_extra_allocations | resource_limit: counting allocator observes **0** allocations for unique list append inside spare capacity, `set_index`, warm `map`/`filter`, record/object field update, long text append/concat inside spare capacity, and inline short-text append; positive control proves a heap list construction allocates |
| tests/phase_342_memory_layer2_test.rs::edge_shared_header_promotion_and_weak_reuse_semantics | weak/shared boundary: local `Shared` clone/drop uses local fast path only; weak handle forces COW; `try_get_mut` returns `SharedBorrowError`; explicit promotion makes weak upgrade atomic and cross-thread shared use sound |
| tests/phase_342_memory_layer2_test.rs::edge_language_map_and_filter_reuse_consuming_transform_on_both_engines | empty/singleton/boundary: language `map`/`filter` consume unique receivers in place on both walker and bytecode engines while preserving shared aliases |
| tests/phase_342_memory_layer2_test.rs::failure_perceus_bounds_and_type_mismatches_are_rejected | failure assertion: non-list `set_index`, empty-list index 0, singleton out-of-bounds indices 1/999 name the error and length; non-container `set_field`/`append`/`append_text`/`try_concat_text` return false; non-list `map`/`filter` return `Error::Runtime` |
| tests/phase_342_memory_layer2_test.rs::edge_explicit_collection_unions_buffered_roots_for_deep_chain | nesting_recursion: 512 unique field writes buffer 512 purple roots; one explicit collection drains all of them while keeping the reachable chain alive |
| tests/phase_342_memory_layer2_test.rs::edge_shared_alias_in_deep_chain_survives_until_the_alias_drops | nesting_recursion/resource: a deep chain with an outside alias stays live across collection and is reclaimed only after the alias drops |
| tests/phase_342_memory_layer2_test.rs::failure_reuse_shared_borrow_and_bounds_return_clean_errors | failure assertion: shared `try_get_mut` reports `SharedBorrowError`, non-list `set_index` and `into_filtered` return `Error::Runtime` |

## Edge-case matrix
- empty — covered: empty list map/filter, empty text append/concat, empty-list `set_index` failure.
- singleton — covered: singleton list map/filter identity, singleton out-of-bounds `set_index` failure.
- boundary — covered: index 0 and len-1 mutation, `set_index` at 1 and 999 on length 1, capacity boundary warm allocations, 10,000 in-place writes / 500 list transforms bounded registry+purple buffer.
- out_of_bounds — covered: `set_index` on empty and singleton lists returns `Error::Runtime` with index and length, never panics.
- type_mismatch — covered: `set_index` on number, `set_field`/`append` on text, `append_text`/`try_concat_text` on numbers, `map`/`filter` on record/text all fail cleanly.
- numeric_boundary — N/A: this phase changes reference-count and container-storage paths, not numeric parsing/arithmetic/equality; inline scalar payloads (`Number`, `YesNo`, `Nothing`) are exercised inside reused lists/records without changing their semantics.
- unicode — covered: escaped quote/backslash/newline, emoji, CJK, combining marks, and RTL Hebrew text in in-place append/concat.
- nesting_recursion — covered: nested record/list/object graph promotion and cross-thread access, real self/mutual cycles through `promote_for_send`, plus 64-round nested container stress under leak verification.
- duplicate_missing_keys — covered: existing field update reuses storage; missing field insert works on unique record/object and copies shared aliases.
- malformed_input — covered: type-mismatched reuse receivers/operands (`Error::Runtime`/false), empty list out-of-bounds, non-function/non-collection parallel validation existing in lib suite; no new parser surface.
- concurrency — covered: promotion racing local clone/drop without losing references, weak upgrade returning None under exclusive writer/detached state (same-thread and cross-thread), guarded same-thread clone/drop, and cross-thread signed shared-delta releases.
- resource_limit — covered: zero-allocation reuse assertions with positive allocation control; leak verifier zero net nodes/indirect/detached after repeated cross-thread stress; repeated mutation registry/purple buffer bound; unwind tests prove panics release both local state and the exclusive write bit.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass (0 warnings) |
| cargo test --lib | 1186 passed, 0 failed |
| cargo test --test phase_342_memory_layer2_test | 13 passed, 0 failed |
| targeted regression suites | phase_155_intrusive_rc_test 16 passed, phase_155_intrusive_rc_resume_test 6 passed, phase_158_purple_roots_test 5 passed, phase_341_leak_verifier_test 20 passed, 0 failed |
| cargo test --all-targets | deferred to CI (not run locally per AGENTS.md local execution discipline) |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-342" | PREFLIGHT CLEAN (exit 0) |

## Invariants touched
- Heap values remain 8-byte NaN-boxed `Value(u64, PhantomData<HeapRc<CycleCell>>)`; no public `Value` variant/layout or language syntax changes.
- Shared handles keep copy-on-write semantics; local-mode headers switch atomically to shared-mode counting at explicit Send boundaries and cannot race local operations during promotion.
- `Shared::try_get_mut`/`make_mut` still refuse mutable borrows while an external weak handle exists, now with the weak count checked while the exclusive lock is held.
- Existing `Shared`/`SharedWeak` public semantics, cycle collector, and leak verifier reporting are preserved; query helpers are additive.

## Known gaps / follow-ups
- Focused same-machine re-measurement on the current runner (Intel Xeon Platinum 8370C, 4 online vCPUs, Linux 7.0.0-1024-azure x86_64, `rustc 1.101.0 (4fe83d837 2026-12-22)`): a 5,000,000-iteration `Shared<Vec<u8>>` clone/drop loop compiled with `rustc -O -C target-cpu=native` measured medians of **60.586 ms** on v0.59.1 vs **23.582 ms** on this tree (**0.389×**, ~2.57× faster). Nine interleaved rounds after 2 warmup rounds: current `[23.441, 23.487, 23.533, 23.541, 23.582, 23.628, 23.716, 23.813, 23.849]` ms, baseline `[60.507, 60.527, 60.562, 60.567, 60.586, 60.591, 60.595, 60.619, 60.645]` ms. `objdump -d --no-show-raw-insn` confirms the local clone branch (`0x1a2e3`–`0x1a314`) and local drop branch (`0x1a526`–`0x1a55e`) contain only plain `mov`/`cmp`/`inc`/`sub`/`cmov` plus TLS counters — no `lock`, `cmpxchg`, `xchg`, or fence; the sole `lock xadd` in each function prologue is the one-time TLS token claim skipped in steady state. This same-host measurement supersedes the earlier review-round figures recorded on a different 4-vCPU EPYC host.
- Explicit collection gathers buffered purple roots together with the registry into one snapshot, then drains only roots buffered by mutations that happened during that sweep. This removes the component-by-component quadratic drain that made `tests/phase_153_cycle_collector_test.rs::edge_deeply_nested_acyclic_chain_is_walked_without_recursion` time out in debug mode; that test now completes in under a second.

Status: DONE
