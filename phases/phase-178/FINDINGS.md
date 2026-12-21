# Phase 178 — Out-of-scope findings

## Cyclic values do not terminate `group_value_hash`

The phase title names "Stable Hashing", and `group_value_hash`
(`src/runtime.rs`) is now iterative over list/record/object/function depth so
deep acyclic values hash without touching the call stack, but it still has no
cycle guard: hashing a value that contains a cycle keeps expanding tasks and
never finishes. Example: a record whose fields hold the record itself, passed
to `collections.counter` / duplicate-key detection.

This is not fixed here because a hash must agree with equality
(`a == b` implies `hash(a) == hash(b)`), and the equality implemented in this
phase is coinductive/bisimulation-based: a one-node self-cycle
(`R1.self = R1`) and a two-node cycle (`R2.self = R3`, `R3.self = R2`) with the
same labels compare equal. A per-path visited marker hashes those two
differently (the revisit happens at depth 1 versus depth 2), and a depth-bounded
unfolding trades that for collisions on deep acyclic values. A canonical hash
for cyclic values needs a bisimulation quotient (hash consing / canonical
unfolding) and its own phase.

Reachability: the language copies before writing (`Value::set_field`), so a
Redblue program cannot build a cyclic value; only a host embedding the runtime
(as in `tests/phase_153_cycle_collector_test.rs`) can. Equality was explicitly
in scope and is now cycle-safe; hashing was not listed in the definition of
done.

## Direct `PartialEq` on `FunctionValue` and `SmallList`

`impl PartialEq for FunctionValue` (`src/value.rs`) compares
`self.captured == other.captured` and `impl PartialEq for SmallList` compares
slices of `Value`; both build a fresh visited set per `Value` comparison, so a
host comparing those types directly (not through `Value`'s `PartialEq`) still
recurses on a cycle. `Value`'s equality no longer routes through either impl.

## Other recursive walkers over values

`cache_value_eq` (`src/runtime.rs`, `lru_cache` argument keys) and
`collect_cycles` in `src/value.rs` have their own traversals; the collector
already uses an explicit work list, and `cache_value_eq` was not touched by
this phase.
