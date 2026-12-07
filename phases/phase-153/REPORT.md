# Phase 153 — Structural Cycle-Break Collector for Records

## Finding reproduced
Reference counting frees a value when its last strong handle drops. A record
whose field holds a closure that captures the same record has no last handle:
the record keeps the closure alive through the field, and the closure keeps the
record alive through its captured scope. Dropping the program binding therefore
left the record's fields storage allocated.

The failing-first check built exactly that graph and observed it through
`Weak<Fields>`:

```redblue
set record to a new record
set record.self to a function that returns record
drop record
# the record's field storage was still alive here
```

The test `edge_self_cycle_is_reclaimed_by_trial_deletion` asserts that after
`drop(record); collect_cycles();` the weak handle can no longer upgrade. It
failed before the change and passes after it.

## What changed
| File | Lines | What |
|---|---|---|
| src/value.rs | +375 / -7 | `Value` keeps its one-word `Arc` handle, now over a `CycleCell<ValueKind>` with the collector's controlled interior write. `collect_cycles()` performs trial deletion over a per-thread registry of weak nodes for lists, records, objects and closures: it deduplicates shared containers, subtracts internal edges, marks nodes reached from an outside reference, clears the outgoing edges of the rest, and lets reference counting free them. The registry keeps its first 1,024 entries inline so ordinary value construction does not allocate merely to register a candidate, and it compacts the spill when it reaches the live-set threshold so the registry remembers live nodes rather than every node ever created. |
| src/interpreter.rs | +11 / -2 | `run_statements` wraps the whole uncollected run in `collect_then`, so collection runs on both `Ok` and `Err` with the returned value held as a root. |
| src/bytecode/vm.rs | +48 / -1 | `BytecodeVm::run` wraps `result.map(|()| self.outcome.clone())` in `collect_then`, the same rule for the bytecode engine, with a unit test that observes a real run reclaiming a cycle. |
| src/lib.rs | +2 / -0 | Re-exports `collect_cycles` for hosts that drop their last handle outside a VM run. The existing value export block is unchanged. |
| tests/phase_153_cycle_collector_test.rs | +331 / -0 | Fourteen tests: self-cycle, direct self-field cycle, two-record cycle, two independent cycles, a genuine 5,000-link deep cycle that stays alive until collection, deep acyclic chain, live-root preservation (record and list roots), empty graph, two failure assertions (collected and twice-collected storage cannot be upgraded), an interpreter-run integration test, and two shared-container tests (one field map, one heap list). A further test in `src/bytecode/vm.rs` covers the bytecode run wiring, and one in `src/value.rs` checks the registry does not grow without bound after 5,000 dead records. |
| tests/memory_model_test.rs | +7 / -9 | Comments only: the hand-built `Rc` cycle now names `collect_cycles` as the runtime remedy instead of claiming Redblue can never break a cycle. No assertion was weakened. |
| MEMORY.md | +50 / -40 | Replaces the "a cycle leaks" limitation with the trial-deletion design, its roots rule and the deterministic/no-background distinction; refreshes the `Shared` and `FunctionValue::body` citation lines. |
| src/bytecode/format.rs | +1 / -1 | Resume fix: the pinned `builtin` citation moves from `src/runtime.rs:3434` to the current line `:3442` after earlier line shifts; the native-study test now checks the live line. |
| NATIVE.md | +2 / -2 | Same `src/runtime.rs` citation update in both places that name `builtin`. |

The source-line citations in `NATIVE.md` were preserved by keeping the edits to
`src/lib.rs`, `src/interpreter.rs`, `src/bytecode/vm.rs` and the existing part of
`src/value.rs` line-count-neutral; the pinned citation test passes.

## Review fixes (round 1)
- The cycle registry now compacts and deduplicates its spill when it reaches a live-set threshold, so it is bounded by the live graph rather than total allocations and end-of-run collection is not linear in every value ever created. A unit test creates 5,000 dead records and checks the registry stays within two inline batches.
- The deep-cycle test now closes `bottom.next` back to the top through the owned map, so it builds a real cycle and fails without the collector.
- Interpreter and bytecode runs are each covered by a test that drops a cycle through a language binding and observes the end-of-run collection.
- Collection now runs on both successful and failed runs by wrapping the whole result.
- `kind_mut` registers a node before handing out a write even when it currently holds a non-cycle variant, so a host converting `nothing` into a record or list stays visible to the collector.

## Review fixes (round 2)
- `CycleCell<T>: Sync` now requires `T: Send + Sync`, because `Value::kind` hands out a shared `&T` and sharing it across threads is sound only when `T: Sync`. A compile-time assertion anchors `ValueKind: Send + Sync` (and therefore `Value: Send + Sync`), so a future payload that is not `Sync` fails to build instead of silently making `Value` unsound.
- Added `shared_field_map_is_counted_once_and_keeps_a_held_cycle` and `shared_heap_list_is_counted_once_and_keeps_a_held_cycle`. Each builds two value nodes over one `Shared<Fields>` or one heap `Shared<Vec<Value>>` that points into a held cycle, keeps both nodes alive through a garbage cycle so the duplicate is actually in the snapshot, and asserts the held cycle is not misclassified as garbage or cleared. The previous suite built every node with its own container, so the dedup branches were unpinned.
- `self_cycle` now closes its edge through the owned field map rather than `set_field`, so the test's closure captures the same node the record holds; previously copy-on-write could leave the closure pointing at the pre-copy node.
- Recorded the real gate count for the test file and listed the integration test in the table below; with the two shared-container tests the file now has fourteen tests, and the gate row records the observed count.
- Documented the collector's true cost: one pass at the end of a run over every still-live record/object/list/closure on the thread, acyclic included, not just nodes that ever acquired a back-edge. This is bounded by the live graph, not total allocations, but a program holding a large acyclic data set still pays one full scan per run.

## Tests added
| Test | Edge class covered |
|---|---|
| edge_self_cycle_is_reclaimed_by_trial_deletion | self-reference through a closure capture; the original leak |
| edge_two_record_cycle_is_reclaimed | mutual record/field cycle built through an already-owned field map |
| edge_deep_cycle_is_reclaimed_without_recursion | 5,000-link cyclic chain collected by the work list, not native recursion |
| edge_deeply_nested_acyclic_chain_is_walked_without_recursion | 20,000-link live chain survives, then is released after dismantling |
| a_live_outside_reference_keeps_a_cycle_alive_until_it_is_dropped | reachability: an outside strong root delays collection until it is dropped |
| edge_empty_graph_collection_is_a_noop | empty candidate graph; reference counting alone freed the record and collection does not revive it |
| edge_collected_cycle_cannot_be_upgraded | failure assertion: a collected cycle's storage cannot be upgraded after collection |
| integration_tree_walk_run_reclaims_a_dropped_cycle | interpreter `run` end-of-run collection frees a cycle whose only binding was reassigned |
| shared_field_map_is_counted_once_and_keeps_a_held_cycle | two record nodes over one field map: duplicate storage counted once, held cycle neither over-counted nor cleared |
| shared_heap_list_is_counted_once_and_keeps_a_held_cycle | two list nodes over one heap `Vec`: duplicate storage counted once, held cycle neither over-counted nor cleared |
| edge_direct_self_field_cycle_is_reclaimed | a record field holding the record directly (no closure) is reclaimed |
| edge_two_independent_cycles_are_both_reclaimed | two separate garbage cycles are both freed in one deterministic pass |
| edge_cycle_held_by_live_list_survives_until_the_list_is_dropped | a live list root keeps a cycle alive, then releases it |
| edge_repeated_collection_leaves_no_upgradable_cycle | failure assertion: idempotent collection cannot revive freed storage |

## Mandatory edge-case matrix
- empty — covered (`edge_empty_graph_collection_is_a_noop`).
- singleton — covered (one-record self-cycle in `edge_self_cycle_is_reclaimed_by_trial_deletion`).
- boundary — covered (two-record mutual cycle, plus 5,000- and 20,000-link chains).
- out_of_bounds — N/A: the collector walks recorded edges; it does not index user data or expose an index operation.
- type_mismatch — N/A: candidates are selected by `ValueKind` variant; scalar variants cannot hold edges and are never registered.
- numeric_boundary — N/A: numbers carry no references and never become cycle nodes.
- unicode — N/A: the collector keys on handle addresses and field/scope iteration, never on text bytes; text values are leaves.
- nesting_recursion — covered (deep cyclic and deep acyclic chains use explicit work lists, never recursion).
- duplicate_missing_keys — covered directly (`shared_field_map_is_counted_once_and_keeps_a_held_cycle` and `shared_heap_list_is_counted_once_and_keeps_a_held_cycle` share one container between two nodes; missing edges simply contribute no internal reference).
- malformed_input — N/A: no parser, file or network input path is added; the collector consumes already-built values.
- resource_limit — covered (deep chains and the graph walk; the registry's first 1,024 entries are inline and only the spill grows).

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 806 passed, 0 failed |
| cargo test --test phase_153_cycle_collector_test | 14 passed, 0 failed |
| cargo test --test {phase_149_allocation,phase_149_value_size,phase_152_small_value,memory_model}_test | 2 + 19 + 11 + 6 passed, 0 failed |
| cargo test --test {collections,object_model,closure_capture,record_keys_values,phase_088_value_contract,bytecode}_test | 49 + 39 + 35 + 6 + 6 + 51 passed, 0 failed |
| cargo test --test bytecode_vm_test | 86 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-153 | PREFLIGHT CLEAN |

## Invariants touched
- `Value` stays one machine word; `ValueKind`, `SmallString` and `SmallList`
  sizes are unchanged. The collector adds no field to a value.
- Reads still copy the handle and writes still copy before mutating; safe code
  has no new interior-mutation path. `CycleCell` only permits the collector's
  write, and only after trial deletion proves the node has no outside handle.
- Collection is deterministic and per thread: the same graph leaves the same
  nodes live and frees the same nodes. A node reachable from a live binding is
  never cleared.
- Deep graphs are walked with explicit vectors, not recursion; both VMs return
  through a single-line helper so no documented source location moved.

## Known gaps / follow-ups
- The registry is thread-local. A cycle created on one thread and dropped on
  another is not seen by the dropping thread's collector. Redblue's VMs run on
  one thread, so this does not affect the language runtime; a future
  multi-threaded host should use a shared registry or call collection on the
  creating thread.
- Automatic collection happens once when a top-level `run` returns. A host that
  keeps a `Value` after that must drop the last handle itself and call
  `redblue::collect_cycles()`; this is documented by the public re-export.
- End-of-run collection is O(live), not O(garbage): it snapshots every
  still-live record, object, list and closure on the thread, including acyclic
  values that can never cycle, and allocates its index/work sets for that whole
  set. It is bounded by the live graph rather than total allocations, but a
  program that keeps a large acyclic data set alive pays one full scan per run.
  Tracking only values that actually acquire a back-edge would remove that scan
  but is deferred.
- The first 1,024 cycle-capable values on a thread register without allocating;
  beyond that the registry spills to a `Vec`. This changes allocation behaviour,
  not which nodes the collector can see, and the allocation-sensitive Phase 149
  and 152 tests pass.
- Several graph-building tests use one test-local `unsafe` `force_insert` to
  step past copy-on-write, because the language surface cannot build that shape.
  The shipped code contains no test-only escape hatch.
- No performance claim is made: this phase adds one bounded, deterministic walk
  at the end of a run. It is not a speedup and does not change bytecode.
- The resumed run's first gate failure was the native-study citation test: the
  pinned `builtin` line had moved from `src/runtime.rs:3434` to `:3442`. That
  citation is fixed; the preflight still prints an under-claimed test-count
  warning because the verifier reads the parent copy of this report before the
  working tree is synced. The warning is reported as a PASS; the gate rows below
  state the counts actually observed in this run.
