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

After the change the integration target passes 5/5, and the library suite
passes 909/909.

## What changed
| File | Lines | What |
|---|---|---|
| src/value.rs | +1035 −299 | New `PurpleBuffer` (deduplicated FIFO of `Weak` roots, cap `PURPLE_BUFFER_CAPACITY = 4096`), `buffer_purple_root`, `take_purple_roots`, `purple_sweep_step_locked`, `collect_cycles_step_locked`; `collect_cycles_locked` drains the buffer in bounded steps and then **unconditionally** runs `full_registry_sweep_locked` so explicit/end-of-run collection always reclaims every registered cycle. The trial deletion is a resumable `PendingSweep` state machine (`SweepPhase::Expand → CountInternal → CountContainers → SeedLiveness → ExternalEdges → ReachLiveness → Clear`) carried in `PENDING_SWEEP` between steps: each step visits at most `PURPLE_SWEEP_NODE_BUDGET = 1024` cycle nodes across those phases, so neither the candidate walk nor the component walk depends on component size, and a component sweep that spends its node budget resumes on the next tick. `sweep_cycle_roots` is now a driver over that same machine for the one-shot registry backstop. `collect_cycles_step_locked` consumes `PURPLE_OVERFLOWED` exactly once right before deciding to run the registry backstop; an overflow raised while the backstop itself runs is left set (a dropped candidate is still in its registry, so the backstop snapshot covers anything raised before it, and anything raised during it is re-armed for the next tick). `PurpleBuffer::push` drops dead roots from the front for other addresses, compacts dead entries before the cap overflows, and keeps a stale dead entry at a reused address until it is popped so forgetting it cannot erase the newer live reservation. `try_collect_cycles_step` reports `Busy` on `WouldBlock` and recovers poisoned locks. New exports: `collect_cycles_step`, `try_collect_cycles_step`, `purple_roots_buffered`, `PurpleSweepReport` (now reporting `examined`, `skipped_dead`, `deferred`, `nodes_visited`, `sweep_pending`, `registry_sweep`), `CycleSweepError`, `PURPLE_SWEEP_BUDGET = 256`, `PURPLE_SWEEP_NODE_BUDGET = 1024`. Unit tests for deferred-root drain, unshared-release child buffering, plain-write/overflow behavior, explicit unconditional sweep, busy refusal, overflow backstop in a cadence step, overflow raised during the backstop, and address reuse. Review round 3 fixes: `PendingSweep` now records a `GRAPH_MUTATION_EPOCH` generation (bumped by `mark_cycle_candidate` and `buffer_purple_root` on every write, release and registration, while excluding the collector's own clear pass via a thread-local `InCollectorSweep` guard) and keeps weak handles to its seeds; `advance` compares the generation on every node visit and re-expands from the seeds when the graph changed while the sweep was parked, so stale `internal`/`remaining` counts can never clear a node that became externally reachable. `collect_cycles_step_locked` discards any parked `PendingSweep` (and clears `report.sweep_pending`) before running the overflow backstop, so the parked snapshot handles are released instead of being counted as outside roots by the backstop's liveness test. Each bounded step compacts dead buffered roots once at the end and accounts them as `skipped_dead`, so a reclaimed component leaves no stale buffered root behind while `examined + skipped_dead + deferred` still accounts for every root buffered before the step. Also fixed the rustdoc intra-doc link from `mark_cycle_candidate` to `mark_cycle_candidate_at`. |
| src/interpreter.rs | +4 −3 | Mid-run cadence calls `collect_then_step(())` instead of the full `collect_then(())`. End-of-run still calls `collect_then` (complete drain plus registry sweep). |
| src/bytecode/vm.rs | +4 −3 | Same cadence change for the bytecode VM. |
| src/lib.rs | +1 −1 | Re-exports the bounded-step API, report/error types and `PURPLE_SWEEP_NODE_BUDGET`. |
| tests/phase_158_purple_roots_test.rs | +68 −15 | Five integration tests: bounded step, 1,000-node cycle, live-root survival, dead-root recovery, empty-buffer no-op. The budget checks assert both bounds: at most `PURPLE_SWEEP_BUDGET` roots examined and at most `PURPLE_SWEEP_NODE_BUDGET` nodes visited per step, with the 1,000-node cycle now proven to need more than one bounded step and to be reclaimed by the carried continuation. |

## Tests added
| Test | Location | Edge class covered |
|---|---|---|
| edge_purple_sweep_is_bounded_per_step | tests/phase_158_purple_roots_test.rs | boundary / budget — examines between 1 and `PURPLE_SWEEP_BUDGET` roots, visits at most `PURPLE_SWEEP_NODE_BUDGET` nodes, accounts every root as examined/skipped/deferred, reclaims only some cycles |
| edge_thousand_node_cycle_is_reclaimed_by_a_bounded_sweep | tests/phase_158_purple_roots_test.rs | resource_limit / nesting — a 1,000-node cycle needs more than one step, each step stays inside the node budget, the continuation reclaims it iteratively |
| edge_live_cycle_reachable_from_a_root_survives_bounded_sweeps | tests/phase_158_purple_roots_test.rs | singleton / live root — a cycle held by a binding survives four steps plus a full drain, then is reclaimed after release |
| edge_sweep_recovers_from_a_dead_purple_root | tests/phase_158_purple_roots_test.rs | failure recovery mid-sweep — a dead buffered root is skipped and counted, later garbage still reclaimed |
| edge_an_empty_purple_buffer_makes_a_step_a_noop | tests/phase_158_purple_roots_test.rs | empty — an empty buffer examines, skips and defers nothing |
| edge_end_of_run_drain_finishes_roots_deferred_by_a_cadence_step | src/value.rs | end-of-run drain after a bounded cadence step deferred roots — tests the re-armed flag and the buffer trigger |
| edge_unshared_container_release_buffers_its_shared_cycle_child | src/value.rs | unshared container release — `note_released_value` does not arm a backstop; the dying container buffers its shared child edge and one bounded step reclaims the cycle without a registry sweep |
| edge_plain_record_writes_do_not_force_registry_sweeps | src/value.rs | resource_limit / repeated writes — over 4,000 fresh record writes and unshared acyclic releases never overflow the buffer or invoke a full registry sweep |
| edge_explicit_collection_clears_overflow_backstop | src/value.rs | resource_limit / overflow — a full buffer arms the backstop, then an explicit drain plus sweep clears it and empties the buffer |
| edge_cadence_step_runs_registry_backstop_on_buffer_overflow | src/value.rs | overflow backstop in one cadence tick — overflowing the buffer then calling `collect_cycles_step_locked` increments `FULL_REGISTRY_SWEEPS`, reclaims a registered orphan the buffer cannot see, and leaves the overflow flag clear |
| edge_overflow_raised_during_the_backstop_survives_for_the_next_step | src/value.rs | overflow flag lifecycle — an overflow raised during the backstop's own sweep is not silently consumed: the flag stays set, the next tick re-arms and runs exactly one more backstop |
| edge_explicit_collection_sweeps_registry_even_with_live_candidates | src/value.rs | explicit collection contract — a released registered cycle is reclaimed even while live buffered candidates keep the buffer non-empty |
| edge_a_busy_collector_refuses_a_bounded_step | src/value.rs | failure assertion (`is_err`, exact `CycleSweepError::Busy`) — a held collection lock makes `try_collect_cycles_step` return the Busy error, then `Ok` after release |
| edge_reused_address_is_buffered_after_stale_root_dies | src/value.rs | dedup / address reuse — a dead buffered address is replaced for a live node reusing the slot, and the stale pop cannot erase the newer reservation |
| edge_mutation_while_parked_restarts_the_sweep_instead_of_clearing_a_reachable_node | src/value.rs | race of ticks / liveness — after a sweep parks following its snapshot, removing an internal edge and creating a new external handle leaves the node's strong count unchanged; the restart must keep the reachable node's edges intact, and the component is still reclaimable once the root is gone |
| edge_overflow_backstop_reclaims_a_parked_component_in_the_same_tick | src/value.rs | overflow backstop with parked sweep — a cycle larger than one step parks in `PENDING_SWEEP`; overflowing the purple buffer then running a cadence step must discard the parked sweep and reclaim the component in that same tick |
| edge_step_compacts_dead_roots_after_a_parked_sweep | src/value.rs | resource_limit / dead-root cleanup — an over-budget parked component followed by a dead buffered root compacts the dead root at step end and counts it as `skipped_dead`; the continuation still reclaims the component |
| edge_step_compacts_dead_roots_but_keeps_live_buffered_roots | src/value.rs | live root preservation — step-end compaction removes only the dead buffered root behind the parked sweep, defers the live root, and the live cycle survives explicit collection until its binding is released |
| edge_busy_bounded_step_preserves_dead_buffer_for_next_step | src/value.rs | failure assertion (`is_err`, exact `CycleSweepError::Busy`) — a refused busy step leaves the dead buffered root untouched, and the next successful step compacts and counts it |
| edge_leftover_purple_roots_on_another_thread_do_not_force_an_acyclic_run_to_collect | src/value.rs | cross-thread isolation — a live purple root left buffered by another thread must not make this thread's acyclic `collect_then` run a collection |
| edge_other_threads_complete_collection_discharges_deferred_purple_work | src/value.rs | obligation lifecycle — a bounded step records this thread's deferred-work epoch; a complete collection on another thread discharges it and reclaims the deferred cycles, so end of run does not collect twice |
| edge_busy_step_preserves_deferred_obligation_until_end_of_run | src/value.rs | failure assertion (`is_err`, exact `CycleSweepError::Busy`) — a refused step leaves the deferred obligation and its roots intact; end-of-run still drains them |
| edge_a_step_interleaved_with_a_release_note_cannot_strand_the_cycle | src/value.rs | release/collector interleaving — a bounded step injected between the release note and the releasing scope's drop must not consume the buffered root while the releasing handle still makes the cycle look live |
| edge_releasing_the_only_handle_of_a_self_cycle_buffers_it | src/value.rs | singleton / boundary — releasing the sole outside handle of a two-handle self-cycle arms the flag, buffers one root, and one bounded step reclaims it |
| edge_a_busy_collector_refuses_a_bounded_step_while_a_release_is_pending | src/value.rs | failure assertion (`is_err`, exact `CycleSweepError::Busy`) — a held collection lock makes `try_collect_cycles_step` refuse instead of blocking |
| edge_dead_roots_at_the_head_do_not_starve_a_live_cycle_in_the_same_step | src/value.rs | dead-root head / budget — two dead weak roots ahead of a garbage self-cycle are both skipped inside one bounded step, the live cycle behind them is examined and reclaimed, and the buffer ends empty |

## Edge-case matrix
| Row | Covered / N/A |
|---|---|
| empty | covered — `edge_an_empty_purple_buffer_makes_a_step_a_noop` |
| singleton | covered — `edge_live_cycle_reachable_from_a_root_survives_bounded_sweeps` (one live root) |
| boundary | covered — `edge_purple_sweep_is_bounded_per_step` (candidate budget and node budget) and `edge_thousand_node_cycle_is_reclaimed_by_a_bounded_sweep` (carried continuation budget) |
| out_of_bounds | N/A — no indexing or slicing was added; the step takes `min(len, budget)` and the clear pass is unchanged |
| type_mismatch | N/A — the change adds no type-checking or coercion path |
| numeric_boundary | N/A — the budget and buffer caps are compile-time constants; no numeric arithmetic on values was added |
| unicode | N/A — no text parsing, formatting or rendering path changed |
| nesting_recursion | covered — `edge_thousand_node_cycle_is_reclaimed_by_a_bounded_sweep` (1,000-node cyclic chain walked by work list, no recursion) |
| duplicate_missing_keys | covered — duplicate purple roots are deduplicated by live address; `edge_reused_address_is_buffered_after_stale_root_dies` proves a freed address is replaced and its stale pop does not erase the new reservation |
| malformed_input | N/A — no source parsing path changed |
| resource_limit | covered — `edge_thousand_node_cycle_is_reclaimed_by_a_bounded_sweep` (node-visit budget across resumed steps), `edge_plain_record_writes_do_not_force_registry_sweeps`, `edge_explicit_collection_clears_overflow_backstop`, `edge_cadence_step_runs_registry_backstop_on_buffer_overflow`, `edge_overflow_raised_during_the_backstop_survives_for_the_next_step`, and `edge_unshared_container_release_buffers_its_shared_cycle_child` |

## Invariants touched
- The `Shared<T>` intrusive header, `Value` variants, copy-on-write semantics and
  the public `collect_cycles()` contract are unchanged. `collect_cycles()` always
  drains the purple buffer in bounded steps and then runs the registry sweep, so
  it reclaims every registered cycle even when a release path never noted the
  handle it dropped or when live candidates kept the buffer non-empty.
- The mid-run cadence runs one bounded step per tick instead of a full-heap
  pass. A step is bounded on both axes: at most `PURPLE_SWEEP_BUDGET` roots are
  examined and at most `PURPLE_SWEEP_NODE_BUDGET` cycle nodes are visited; a
  component sweep that spends its budget is parked in `PENDING_SWEEP` and
  resumed next tick. Because the graph can mutate between those ticks, a parked
  sweep records the mutation generation its snapshot was taken at and re-expands
  from its seeds whenever a write or release happened while it was parked, so a
  stale snapshot can never clear a node that became reachable. A buffer overflow
  still runs the registry backstop in that tick so discarded candidates cannot
  leave a cycle alive until the run returns: it first discards any parked sweep
  so its snapshot handles are not mistaken for outside roots, and an overflow
  raised while that backstop runs stays set for the next tick.
- An unshared release is handled at node teardown: `CycleCell`'s drop hook
  walks only the direct child edges of the node that actually dies and buffers
  any child that remains shared. The amortized cost is O(1) per edge and
  no per-release subtree traversal is done; function caches are inspected only
  when the dying node owns the only cache handle.
- Test-only late handles are held across the whole collection so the
  late-handle re-check tests exercise both the bounded drain and the registry
  sweep.
- `hold_cycle_collection` is no longer exported in the public API; the
  busy-refusal test lives in `src/value.rs` as a unit test instead of exposing
  the collection lock guard.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 909 passed, 0 failed |
| cargo test --test phase_158_purple_roots_test | 5 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-158" | PREFLIGHT CLEAN |

## Resumed-attempt fix (second resume)
The gate failed `interpreter::tests::edge_a_mid_run_collected_cycle_cannot_be_revived`
(flaky in the full lib suite; reproduced 1 in ~10 runs, and 30/30 clean after the
fix). Root cause was a race in the phase's release-note ordering, not a test gap:

- `note_released_value(&value)` buffered a purple root *before* the releasing
  binding dropped its own strong handle. A bounded step interleaved in that
  window found the node externally reachable (the releasing handle), cleared
  nothing, and popped the only buffered root. The subsequent drop then left the
  component garbage with no candidate, so no later bounded step or end-of-run
  drain could see it, and the mid-run cadence test never observed reclamation.
- `note_released_value` now takes the released `Value` by value: it captures a
  weak handle and the address, **drops the caller's handle first**, buffers the
  surviving node, and only then arms the candidate flag. Dropping before
  buffering makes the root describe the post-release graph so any interleaved
  step reclaims it; buffering before arming means a complete collection that
  slipped between the drop and the buffer still leaves a pending candidate.
  Every release site now passes the moved-out handle (`interpreter::pop_scope`,
  bytecode `pop_local_scope`/`clear_local_scope`/`restore_shadowed`, and
  `Value::set_field`/`note_released_optional`), and the existing unit tests were
  updated to move the value they were already releasing.
- A test-only `RELEASE_STEP_HOOK` in `note_released_optional` runs a bounded
  step at that exact interleaving point, making the regression deterministic.
- The process-wide collector state (purple buffer, candidate flag, parked sweep,
  mutation journal) also let parallel lib tests consume each other's cadence
  ticks or starve a tick with another test's parked large sweep. The existing
  `test_lock` is now a crate-wide `lock_cycle_tests()` (test-only) taken by the
  cycle tests in `interpreter.rs` and `bytecode/vm.rs` as well as
  `value.rs`; no assertion was weakened, removed, or re-scoped. After the fix,
  45 consecutive full `cargo test --lib` runs passed with 0 failures.

## Resumed-attempt fix
The gate failed `value::cycle_registry_tests::edge_acyclic_live_graph_does_not_force_end_of_run_collection`
with `left: 1, right: 0`: `collect_then` triggered on process-wide leftover
purple state (`purple_roots_buffered()`, `sweep_pending()`,
`cycle_backstop_pending()`), so any concurrent test thread that buffered a root
made an unrelated acyclic run pay a collection. The end-of-run obligation is
now per-thread: a bounded step that leaves work behind records the current
`FULL_DRAIN_EPOCH` in a thread-local `DEFERRED_PURPLE_EPOCH`, and any complete
`collect_cycles_locked` advances the epoch to discharge every earlier
obligation. `collect_then` drains when the candidate flag is armed or this
thread has an undischarged deferred obligation. `sweep_pending` is now
`#[cfg(test)]` because it is only used by unit tests.

## Review round 1 fix
- `purple_sweep_step_locked` previously broke out of the component loop as
  soon as `take_purple_roots(1)` returned an empty batch due to a dead root at
  the head of the buffer, even though `skipped_dead == 1`. A run of N dead
  roots ahead of a live candidate therefore consumed only one dead entry per
  cadence tick and starved reclamation of the live garbage behind them. The
  loop now charges dead pops against the same `PURPLE_SWEEP_BUDGET` and
  `continue`s when `skipped_dead > 0`, breaking only when the buffer is truly
  empty. Added `edge_dead_roots_at_the_head_do_not_starve_a_live_cycle_in_the_same_step`,
  which fails on the old loop (`examined == 0`, cycle left alive) and passes
  with the fix.
- Removed the stale rustdoc block that described the deleted `TEST_LOCK` from
  `lock_purple_buffer`; the real test lock documents `cycle_test_lock`.
- The MINOR non-blocking note about `note_graph_mutation_at` contending on the
  global journal mutex on every write is left as a follow-up: it is a
  performance observation (the reviewer confirmed no deadlock or correctness
  defect), and making the journal fast path lock-free requires preserving the
  cross-thread publication ordering between the epoch and the journal entry.

## Known gaps / follow-ups
- One bounded step's work is capped by `PURPLE_SWEEP_NODE_BUDGET` node visits
  plus the outgoing edges of the node a step stopped on; a single node's own
  fan-out (its container size) is part of that node's visit, not the component's
  size.
- The purple buffer holds `Weak` handles and an address map; an entry can only
  be dropped by a sweep or by the cap overflow, both of which leave the registry
  responsible for the dropped candidate. The registry sweep remains O(live) and
  is expected at explicit/end-of-run collection and on overflow recovery.
