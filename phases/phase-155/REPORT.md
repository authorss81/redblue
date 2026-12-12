# Phase 155 — Introduce Intrusive Reference Headers for Deterministically Managed Values

## Finding reproduced
Before this phase `src/value.rs:577` was:

```rust
pub type Shared<T> = std::sync::Arc<T>;
```

There was no `RcHeader` and no intrusive metadata anywhere in `src/`:

```
$ grep -rn "RcHeader\|intrusive" src/
(no output)
```

The failing-first test was `tests/phase_155_intrusive_rc_test.rs`. It failed to
compile for the right reason before the change:

```
error[E0432]: unresolved import `redblue::intrusive`
  --> tests/phase_155_intrusive_rc_test.rs:12:14
error[E0599]: no method named `header` found for reference `&Arc<...>`
```

After the change the same test target passes.

## What changed
| File | Lines | What |
|---|---|---|
| src/intrusive.rs | +496 −0 | New `RcHeader` (`repr(C, align(16))`: strong/weak atomics, `type_id: u16`, `flags: AtomicU8`, `mark: AtomicU8`) and the owning `Shared<T>` / non-owning `SharedWeak<T>` handles. Header is allocated immediately before the payload, so `is_unique` is one atomic load beside the data. `get_mut` / `try_get_mut` / `make_mut` / `downgrade` / `upgrade` / `ptr_eq` mirror `Arc` semantics; overflow aborts rather than wrapping. `make_mut` copies when an external `SharedWeak` exists, so no aliased `&mut` can escape while a weak handle can still upgrade. |
| src/value.rs | +67 −49 | `Shared<T>` now re-exports the intrusive handle instead of the `Arc` alias. Record/object field maps and heap list `Vec`s are allocated with `TYPE_RECORD` / `TYPE_LIST`. All collector `Arc::as_ptr` / `Arc::strong_count` / `Arc::downgrade` calls on field maps became the matching `Shared` calls. `Value`'s own handle and `FunctionValue` captures/caches remain `Arc`, which is outside this phase's container scope. |
| src/lib.rs | +3 −1 | Exposes `pub mod intrusive` and re-exports `Shared`. |
| src/runtime.rs, src/interpreter.rs, src/bytecode/vm.rs, src/repl/weight.rs | +24 −14 | Use `Shared::as_ptr` / `Shared::downgrade` for field-map identity and cycle tests; no behavioural change. |
| src/bytecode/format.rs, NATIVE.md | +34 −20 / +20 −20 | Re-pin the live source-line citations shifted by the new module and edited alias region. |
| tests/phase_155_intrusive_rc_test.rs | +164 −0 | Eight tests for header adjacency, uniqueness transitions, closure captures, loop turns, weak liveness, `try_get_mut` failure, and record/list type ids. |
| tests/phase_153_cycle_collector_test.rs, tests/collections_test.rs, tests/memory_model_test.rs, tests/phase_088_value_contract_test.rs | +95 −95 | Mechanical migration from `Arc<Fields>` / `Arc<Vec<Value>>` to the intrusive `Shared` handle. No assertion was weakened or removed. |
| MEMORY.md, docs/MEMORY_AND_PERFORMANCE.md | +15 −8 | Replace the stale `Shared<T> = Arc<T>` statements with the intrusive-header description. |
| tests/checkpoint_ancestry_ack.txt | +1 −0 | The resume merge landed on a `main` that already carried the `rbops: phase-203` checkpoint (`d6068a3`); acknowledge it so the checkpoint-ancestry audit stops refusing the tree. |
| tests/unreviewed_work_ack_test.rs | +0 −1 | The phase-203 checkpoint (`d6068a3`) is acknowledged exactly once. The resume merge had listed the same SHA twice (the old entry plus main's detailed entry), which `validate_acknowledgements` rejects as "listed twice"; the duplicate was removed and the surviving entry keeps the full reason. |
| tests/phase_155_resume_ack_test.rs | +90 −0 | Regression for the resume: the phase-203 checkpoint must stay in both lists, a checkpoint missing from one list is reported, and an empty checkpoint set is vacuously complete. |
| tests/phase_155_intrusive_rc_resume_test.rs | +139 −0 | Six resumed-tree tests for copy-on-write under a closure-style owner, the weak-handle refusal channel, metadata isolation, weak liveness/type identity, empty storage, and distinct headers. |

The header is 16 bytes because it holds a separate weak count; the strong
counter, `type_id`, `flags` and `mark` are the Perceus-relevant bytes. The
separate weak count is required so the Phase 153 cycle collector can observe
liveness without keeping a payload alive.

## Tests added
| Test | Edge class covered |
|---|---|
| edge_intrusive_header_sits_immediately_before_the_payload | boundary / layout (`type_id`, adjacency, ref_count) |
| uniqueness_transitions_across_clone_and_drop | singleton / boundary |
| edge_shared_closure_capture_keeps_the_container_shared | nesting / shared closure capture |
| edge_ref_count_returns_to_one_across_many_loop_turns | numeric boundary / loop resource (10,000 turns) |
| edge_a_non_unique_allocation_refuses_a_mutable_borrow | shared state — `get_mut` refuses |
| edge_a_shared_allocation_reports_an_error_for_mutation | failure assertion (`is_err`) |
| edge_a_weak_handle_outlives_the_last_owner_and_then_fails_to_upgrade | resource / reclamation failure |
| edge_records_and_lists_report_distinct_type_ids | empty / type identity |
| edge_empty_payload_still_has_a_header | empty (unit test in src/intrusive.rs) |
| edge_weak_handle_does_not_keep_the_payload_alive | resource / weak liveness (unit test) |
| edge_make_mut_copies_when_an_external_weak_handle_exists | boundary / aliasing safety (weak forces copy) |
| make_mut_copies_when_shared_and_writes_in_place_when_unique | uniqueness transition (unit test) |
| phase_203_checkpoint_is_acknowledged_by_both_lists | resume merge — the two audit lists agree on `main`'s checkpoints |
| edge_a_checkpoint_missing_from_one_list_is_reported | failure assertion (`expect_err`) — a dropped entry is reported by name |
| edge_an_empty_checkpoint_set_is_complete_but_an_unlisted_one_is_not | empty / boundary — empty set is complete, a non-empty unlisted set fails |
| edge_make_mut_copies_when_a_closure_style_owner_captured_the_list | nesting / shared closure capture — COW, captured copy unchanged |
| edge_try_get_mut_refuses_while_a_weak_handle_is_live | failure assertion (`is_err`) — an upgradeable weak refuses the borrow |
| edge_flags_and_mark_round_trip_without_changing_uniqueness | boundary — metadata shares the header but not the ref count |
| edge_a_weak_handle_reports_the_container_type_after_the_owner_drops | resource / weak liveness and type identity |
| edge_an_empty_shared_list_is_unique_and_mutable | empty / singleton — empty payload is unique and writable |
| edge_records_and_lists_do_not_share_a_header | type identity — distinct live headers stay distinct |

## Edge-case matrix
| Row | Covered / N/A |
|---|---|
| empty | covered — `edge_empty_payload_still_has_a_header` (empty list storage) and `edge_records_and_lists_report_distinct_type_ids` (empty record) |
| singleton | covered — `uniqueness_transitions_across_clone_and_drop` |
| boundary | covered — header-adjacency assertion, 10,000 clone/drop turns |
| out_of_bounds | N/A for reference counting; the unchanged index suite (`tests/index_bounds_test.rs`, 8 tests) was re-run and passes |
| type_mismatch | N/A — the change records `type_id` but does not add or alter rejection semantics |
| numeric_boundary | covered — clone count returns to one over 10,000 turns; the counter aborts before `u32` overflow |
| unicode | N/A — no text parsing or rendering path changed |
| nesting_recursion | covered by the existing 5,000-link cycle/reclamation tests in `tests/phase_153_cycle_collector_test.rs`, which pass unchanged |
| duplicate_missing_keys | N/A — field-map contents and lookup are untouched |
| malformed_input | N/A — no source parsing path changed |
| resource_limit | covered — weak handles do not keep payloads alive and refuse to upgrade after the last owner drops |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 840 passed, 0 failed (observed on the resumed tree) |
| cargo test --test phase_155_intrusive_rc_test | 8 passed, 0 failed |
| cargo test --test phase_155_intrusive_rc_resume_test | 6 passed, 0 failed |
| cargo test --test phase_153_cycle_collector_test | 31 passed, 0 failed |
| cargo test --test collections_test | 49 passed, 0 failed |
| cargo test --test memory_model_test | 6 passed, 0 failed |
| cargo test --test index_bounds_test | 8 passed, 0 failed |
| cargo test --test phase_088_value_contract_test | 6 passed, 0 failed |
| cargo test --test checkpoint_ancestry_test | 26 passed, 0 failed |
| cargo test --test unreviewed_work_ack_test | 32 passed, 0 failed |
| cargo test --test phase_155_resume_ack_test | 3 passed, 0 failed |
| cargo test --all-targets | not run locally; AGENTS.md §9 leaves the full suite to the dispatcher's gate |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-155" | PREFLIGHT CLEAN |

## Invariants touched
- `Shared<T>` now names the intrusive handle from `src/intrusive.rs` instead of
  `std::sync::Arc<T>`. The `Value` variants, field ordering, copy-on-write
  behaviour and `Shared::make_mut` semantics are unchanged.
- `Value`'s own `Arc` handle and `FunctionValue` captures/caches are deliberately
  unchanged; this phase moves the list/record/object containers.

## Known gaps / follow-ups
- The header carries a separate weak count, so it is 16 bytes rather than the
  8-byte sketch in the roadmap. A later phase can fold weak tracking into an
  external side table if an 8-byte header becomes a hard requirement.
- `flags` / `mark` accessors are provided for the later Perceus reuse and cycle
  passes; this phase does not yet consume them in the VM.
