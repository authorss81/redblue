# Phase 342 — MEM-001 Layer 2: Thread-Local Non-Atomic Rc, Send-Boundary Isolation, and Perceus Reuse (FBIP)

## What changed
| File | Lines | What |
|---|---|---|
| src/intrusive.rs | +993 −31 | Thread-owned `RcHeader` (`MODE_LOCAL`) with a packed 32-bit owner word (shared bit, in-flight bit, 30-bit thread token), one relaxed probe + 32-bit `swap` + `Release` exit store for the promotion handshake (no `SeqCst`, no separate handshake word), `LocalSection` and `ExclusiveWriteGuard` RAII cancellation for unwind safety, shared-mode atomic fallback guarded by `WRITER_BIT`, and diagnostic `shared_rc_atomic_operations` / `rc_promotion_operations` / `local_rc_fast_path_operations` counters |
| src/value.rs | +804 −177 | `Value::promote_for_send` recursive graph promotion (record/object/list/function scopes and caches, cycle-safe and idempotent; `CapturedScope` storage is std `Arc<IndexMap<String, Value>>`, so only child values need promotion), Perceus/FBIP unique-owner in-place helpers (`take_unique_list_items`, `put_unique_list_items`, `with_unique_kind_mut`) guarded by RAII exclusive write locks, `Value::append`/`set_index`/`set_index_at`/`into_mapped`/`into_filtered`/`set_field`/`append_text`/`try_concat_text`, list/record/object/text copy-on-write on shared handles, and `SharedBorrowError` propagation on failed exclusive borrows |
| src/channel.rs | +31 | Promote the complete value graph at the channel send boundary only after validation succeeds, plus a rejected-send fast-path regression test |
| src/parallel.rs | +52 | Promote `parallel.run` task closures and collection-call input graphs only after all type, arity and capacity validation succeeds; regression test ensures rejected calls leave inputs local |
| src/bytecode/vm.rs | +185 −39 | Consuming unique-receiver `map`/`filter` reuse in the bytecode VM, plus fallible `record_list_answer` returning `Result<()>` with `checked_sub(1)`, bounds/current-item validation, propagated `set_index` failures, and `write` advancing only after a successful retain/write |
| src/interpreter.rs | +59 −60 | Consuming unique-receiver `map`/`filter` reuse in the tree-walking interpreter, preserving copy-on-write for shared receivers |
| src/runtime.rs | +8 −4 | Text `+` reuses a unique left text via `Value::try_concat_text` before falling back to `SmallString::concat`; owned list builtins use the unique-owner reuse helpers |
| tests/phase_342_memory_layer2_test.rs | +1145 | 12 integration tests covering zero shared atomic RMW on local heap clone/drop, recursive Send-boundary promotion, cross-thread channel/parallel leak verification, unique-owner List/Record/Object/Text reuse, zero-extra-allocation paths with counting allocator, weak/shared header promotion semantics, language-level consuming map/filter reuse on both engines, explicit collection buffering, and explicit type/bounds failure diagnostics |
| docs/PERFORMANCE_HISTORY.md | +70 | Same-machine v0.59.1 vs current release benchmark table, hardware profile, deterministic RC/allocation evidence, and re-measured focused heap-clone handshake note |
| phases/phase-342/REPORT.md | new | This report |

## Tests added
| Test | Edge class covered |
|---|---|
| src/channel.rs::tests::edge_rejected_channel_send_leaves_local_value_unpromoted | failure/rejection: a closed-channel send fails without promoting the sender's local value graph |
| src/intrusive.rs::tests::edge_local_section_unwind_clears_inflight_flag | unwind/resource: a panic inside a local section clears the in-flight bit and lets promotion proceed |
| src/intrusive.rs::tests::edge_promotion_races_local_count_updates_without_losing_references | concurrency: promotion racing local add_ref/release_ref never loses a count update |
| src/intrusive.rs::tests::edge_local_weak_release_saturates_instead_of_panicking | boundary: weak release saturates at zero instead of underflowing |
| src/parallel.rs::tests::edge_rejected_parallel_calls_leave_inputs_on_local_fast_path | failure/rejection: rejected `parallel.run`/`parallel.map` calls leave inputs local and unpromoted |
| src/value.rs::representation_invariants_tests::edge_unique_mutation_unwind_releases_exclusive_write_lock | unwind/resource: a panic in `with_unique_kind_mut` clears `WRITER_BIT` so weak upgrades and later in-place writes do not hang |
| tests/phase_342_memory_layer2_test.rs::edge_local_heap_clone_and_drop_perform_zero_shared_atomic_operations | single-thread heap clone/drop performs **0** `shared_rc_atomic_operations` and **0** promotions while `local_rc_fast_path_operations` advances; positive control proves a promoted handle increments the shared counter |
| tests/phase_342_memory_layer2_test.rs::edge_send_boundary_promotes_entire_nested_graph_and_is_idempotent | nesting_recursion: nested list/record/object graph promotion, idempotent second pass, worker copy-on-write isolation |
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
- boundary — covered: index 0 and len-1 mutation, `set_index` at 1 and 999 on length 1, capacity boundary warm allocations.
- out_of_bounds — covered: `set_index` on empty and singleton lists returns `Error::Runtime` with index and length, never panics.
- type_mismatch — covered: `set_index` on number, `set_field`/`append` on text, `append_text`/`try_concat_text` on numbers, `map`/`filter` on record/text all fail cleanly.
- numeric_boundary — N/A: this phase changes reference-count and container-storage paths, not numeric parsing/arithmetic/equality; inline scalar payloads (`Number`, `YesNo`, `Nothing`) are exercised inside reused lists/records without changing their semantics.
- unicode — covered: escaped quote/backslash/newline, emoji, CJK, combining marks, and RTL Hebrew text in in-place append/concat.
- nesting_recursion — covered: nested record/list/object graph promotion and cross-thread access, plus 64-round nested container stress under leak verification.
- duplicate_missing_keys — covered: existing field update reuses storage; missing field insert works on unique record/object and copies shared aliases.
- malformed_input — covered: type-mismatched reuse receivers/operands (`Error::Runtime`/false), empty list out-of-bounds, non-function/non-collection parallel validation existing in lib suite; no new parser surface.
- resource_limit — covered: zero-allocation reuse assertions with positive allocation control; leak verifier zero net nodes/indirect/detached after repeated cross-thread stress; unwind tests prove panics release both the local in-flight bit and the exclusive write bit.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass (0 warnings) |
| cargo test --lib | 1180 passed, 0 failed |
| cargo test --test phase_342_memory_layer2_test | 12 passed, 0 failed |
| cargo test --all-targets | deferred to CI (not run locally per AGENTS.md local execution discipline) |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-342" | PREFLIGHT CLEAN |

## Invariants touched
- Heap values remain 8-byte NaN-boxed `Value(u64, PhantomData<HeapRc<CycleCell>>)`; no public `Value` variant/layout or language syntax changes.
- Shared handles keep copy-on-write semantics; local-mode headers switch atomically to shared-mode counting at explicit Send boundaries and cannot race local operations during promotion.
- Existing `Shared`/`SharedWeak` public semantics, cycle collector, and leak verifier reporting are preserved; query helpers are additive.

## Known gaps / follow-ups
- Focused same-machine re-measurement after review round 1 (AMD EPYC 7763, 4 vCPUs, `rustc 1.101.0`): a 5,000,000-iteration `Shared<Vec<u8>>` clone/drop loop compiled with `rustc -O -C target-cpu=native` measured medians of 22.69 ms on v0.59.1 vs 25.41 ms on this tree (0.89×), replacing the prior two-`SeqCst` handshake (previously reported 0.87×) with one relaxed owner probe, one 32-bit `swap`, and one `Release` exit store. The remaining ~11% overhead is the TLS owner check plus the sound promotion handshake versus a bare atomic increment/decrement; wall-clock recovery via static RC elision/borrow inference remains Layer 4 (phase-344) work.
- Explicit collection now gathers buffered purple roots together with the registry into one snapshot, then drains only roots buffered by mutations that happened during that sweep. This removes the component-by-component quadratic drain that made `tests/phase_153_cycle_collector_test.rs::edge_deeply_nested_acyclic_chain_is_walked_without_recursion` time out in debug mode; that test now completes in under a second.

Status: DONE
