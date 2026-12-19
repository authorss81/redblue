# Phase 158 — Add Incremental Bacon-Rajan Cycle Collector Pass

## Finding reproduced

The collector snapshotted every registered cycle node on every pass:

```
$ grep -n "live_cycle_registries\|for registry in registries" src/value.rs
```

Before this phase `collect_cycles_locked()` cloned every entry of every
per-thread registry into `nodes` before doing anything else, so one pass cost
O(live heap) regardless of how many objects were dirty. There was no purple
candidate buffer, no bounded step, and no way to observe or advance collection
incrementally.

The failing-first test was `tests/phase_158_purple_roots_test.rs`. It failed to
compile for the right reason before the change:

```
error[E0432]: unresolved imports `redblue::collect_cycles_step`,
  `redblue::hold_cycle_collection`, `redblue::purple_roots_buffered`,
  `redblue::try_collect_cycles_step`, `redblue::PURPLE_SWEEP_BUDGET`
  --> tests/phase_158_purple_roots_test.rs:19:21
```

After the change the integration target passes 5/5, and the phase's four unit
tests in `src/value.rs` pass.

## What changed
| File | Lines | What |
|---|---|---|
| src/value.rs | +545 −15 | New `PurpleBuffer` (deduplicated FIFO of `Weak` roots, cap `PURPLE_BUFFER_CAPACITY = 4096`), `buffer_purple_root`, `take_purple_batch`, `purple_sweep_step_locked`, `collect_cycles_step_locked`; `collect_cycles_locked` drains the buffer in bounded steps and falls back to the registry snapshot only when a release left no live candidate (`UNTRACKED_RELEASE`) or the buffer overflowed (`PURPLE_OVERFLOWED`). The old snapshot-plus-trial-deletion body is extracted as `full_registry_sweep_locked` / `sweep_cycle_roots` and seeded from the purple batch instead of the whole heap. `register_cycle_node` buffers every write-published node; `note_released_value` buffers a still-shared release and flags a full pass for a last-handle release. `PurpleBuffer` stores each address's weak handle so a dead buffered address is replaced instead of suppressing a reused slot, and a stale entry popped later cannot erase the newer reservation. `collect_cycles_step_locked` runs the registry backstop in the same tick when `UNTRACKED_RELEASE` or `PURPLE_OVERFLOWED` is set, so a cadence step reclaims an unshared-container release mid-run instead of leaking until end of run. `try_collect_cycles_step` recovers from a poisoned lock and reports `Busy` only on `WouldBlock`. New `collect_cycles_step`, `try_collect_cycles_step`, `purple_roots_buffered`, `PurpleSweepReport`, `CycleSweepError`, `PURPLE_SWEEP_BUDGET = 256`; unit tests for deferred-root drain, cadence backstop, busy refusal and address reuse. |
| src/interpreter.rs | +4 −3 | Mid-run cadence calls `collect_then_step(())` instead of the full `collect_then(())`. End-of-run still calls `collect_then` (complete drain). |
| src/bytecode/vm.rs | +4 −3 | Same cadence change for the bytecode VM. |
| src/lib.rs | +4 −1 | Re-exports the bounded-step API and its report/error types. |
| tests/phase_158_purple_roots_test.rs | +307 −0 | Five integration tests: bounded step, 1,000-node cycle, live-root survival, dead-root recovery mid-sweep, empty-buffer no-op. |

## Tests added
| Test | Location | Edge class covered |
|---|---|---|
| edge_purple_sweep_is_bounded_per_step | tests/phase_158_purple_roots_test.rs | boundary / budget — examines exactly `PURPLE_SWEEP_BUDGET`, defers the rest, reclaims only some cycles |
| edge_thousand_node_cycle_is_reclaimed_by_a_bounded_sweep | tests/phase_158_purple_roots_test.rs | resource_limit / nesting — one bounded step reclaims a 1,000-node cycle iteratively |
| edge_live_cycle_reachable_from_a_root_survives_bounded_sweeps | tests/phase_158_purple_roots_test.rs | singleton / live root — a cycle held by a binding survives four steps plus a full drain, then is reclaimed after release |
| edge_sweep_recovers_from_a_dead_purple_root | tests/phase_158_purple_roots_test.rs | failure recovery mid-sweep — a dead buffered root is skipped and counted, later garbage still reclaimed |
| edge_an_empty_purple_buffer_makes_a_step_a_noop | tests/phase_158_purple_roots_test.rs | empty — an empty buffer examines, skips and defers nothing |
| edge_end_of_run_drain_finishes_roots_deferred_by_a_cadence_step | src/value.rs | end-of-run drain after a bounded cadence step deferred roots — tests the re-armed flag and the buffer trigger |
| edge_cadence_step_runs_registry_backstop_for_an_untracked_release | src/value.rs | failure/backstop — an unshared container release arms `UNTRACKED_RELEASE` and a cadence step reclaims the cycle mid-run without returning from the run |
| edge_a_busy_collector_refuses_a_bounded_step | src/value.rs | failure assertion (`is_err`) — a held collection lock makes `try_collect_cycles_step` return `Err(Busy)`, then `Ok` after release |
| edge_reused_address_is_buffered_after_stale_root_dies | src/value.rs | dedup / address reuse — a dead buffered address is replaced for a live node reusing the slot, and the stale pop cannot erase the newer reservation |

## Edge-case matrix
| Row | Covered / N/A |
|---|---|
| empty | covered — `edge_an_empty_purple_buffer_makes_a_step_a_noop` |
| singleton | covered — `edge_live_cycle_reachable_from_a_root_survives_bounded_sweeps` (one live root) |
| boundary | covered — `edge_purple_sweep_is_bounded_per_step` (exactly the 256-root budget, remainder deferred) |
| out_of_bounds | N/A — no indexing or slicing was added; the step takes `min(len, budget)` and the clear pass is unchanged |
| type_mismatch | N/A — the change adds no type-checking or coercion path |
| numeric_boundary | N/A — the budget and buffer caps are compile-time constants; no numeric arithmetic on values was added |
| unicode | N/A — no text parsing, formatting or rendering path changed |
| nesting_recursion | covered — `edge_thousand_node_cycle_is_reclaimed_by_a_bounded_sweep` (1,000-node cyclic chain walked by work list, no recursion) |
| duplicate_missing_keys | covered — duplicate purple roots are deduplicated by address with a live-weak check; `edge_reused_address_is_buffered_after_stale_root_dies` proves a freed address is replaced and its stale pop does not erase the new reservation |
| malformed_input | N/A — no source parsing path changed |
| resource_limit | covered — `edge_thousand_node_cycle_is_reclaimed_by_a_bounded_sweep`, the buffer cap (`PURPLE_BUFFER_CAPACITY`) overflow backstop, and `edge_cadence_step_runs_registry_backstop_for_an_untracked_release` for a mid-run full pass when the candidate set is incomplete |

## Invariants touched
- The `Shared<T>` intrusive header, `Value` variants, copy-on-write semantics and
  the public `collect_cycles()` contract are unchanged. `collect_cycles()` still
  reclaims every registered cycle; it now drains the purple buffer in bounded
  steps and only falls back to the full registry snapshot when a release left no
  live candidate behind or the buffer overflowed.
- The mid-run cadence now runs one bounded step per tick instead of a full-heap
  pass, so a running program's pause is bounded by the candidate set. When a
  last-handle release or buffer overflow makes the candidate set incomplete, the
  same tick runs the registry backstop so such a cycle cannot leak until the run
  returns.
- `hold_cycle_collection` is no longer exported in the public API; the
  busy-refusal test lives in `src/value.rs` as a unit test instead of exposing
  the collection lock guard.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 844 passed, 0 failed |
| cargo test --test phase_158_purple_roots_test | 5 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-158" | PREFLIGHT CLEAN |

## Known gaps / follow-ups
- One bounded step's cost is bounded by the number of candidates it examines
  (256) plus the components they reach; a single candidate at the head of a
  large live component still walks that component. Fully bounding the component
  walk would need a gray-stack continuation carried across steps.
- The purple buffer holds `Weak` handles and an address map; an entry can only
  be dropped by a sweep or by the cap overflow, both of which leave the registry
  backstop responsible for the dropped candidate.
