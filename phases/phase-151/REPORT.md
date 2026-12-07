# Phase 151 — Inline Caching (IC) for Record & Module Member Lookups

## Reproduction (before the change)

`runtime::property` (`src/runtime.rs:256`) called `fields.get(name)` on the
record's `IndexMap` on every `LOAD_PROPERTY`, so every field read hashed the
field name again. The smallest observable reproduction was a bytecode-VM
workload that reads one field of a 200-field record repeatedly:

```sh
python3 - <<'PY'
fields = ", ".join(f"f{i}: {i}" for i in range(200))
body = "\n".join("    set total to total + p.f199" for _ in range(40))
open('target/tmp/ic_bench4.rb', 'w').write(
    f"set p to {{{fields}}}\nset total to 0\nrepeat 100000 times\n{body}\nend\nsay total\n")
PY
target/tmp/rb-before compile target/tmp/ic_bench4.rb -o target/tmp/bench-before.rbc
target/tmp/rb-before vm target/tmp/bench-before.rbc
```

The base release binary took **1.87 s** (median of five runs) for the
4,000,000 dynamic field reads; the only work the interpreter did per read was
the dynamic `IndexMap` lookup. The finding still reproduces on `main`.

## What changed

| File | Lines | What |
|---|---|---|
| src/bytecode/vm.rs | +200 −8 | `LOAD_PROPERTY` now consults a direct-mapped per-VM inline cache keyed by the chunk and constant that name the field. Each site remembers up to four record-shape/offset pairs. A hit is a slot mask, a site-key compare, one `IndexMap::get_index`, and a field-name check. A shape miss, moved key, copied storage, or missing field falls back to the original dynamic lookup; the facilities were left untouched, so non-record/date/duration receivers keep the exact old path. |
| src/bytecode/vm.rs | +10 (included above) | Public `inline_cache_hits()` / `inline_cache_misses()` accessors; the counters reset at the start of each `run` along with the cache table. |
| tests/phase_151_inline_cache_test.rs | +189 | New targeted suite (8 tests) covering monomorphic hits, polymorphic shapes, mutated storage, missing fields, nesting, duplicate keys, singleton/boundary fields, and the non-object runtime failure. |
| docs/PERFORMANCE_HISTORY.md | +39 | Phase 151 row and detailed same-machine before/after report. |
| NATIVE.md, src/bytecode/format.rs | +11 −11 | The study-citation coordinates moved when the new code and performance row were inserted; the documented lines and the citation test were updated together. |

The `.rbc` format and opcode table are unchanged. Both binaries compile the
benchmark to byte-identical files (`cmp` reports no difference).

## Performance

Measured back-to-back on the same machine (`AMD EPYC 7763`, 4 vCPU visible,
`rustc 1.100.1`, release builds), alternating five runs per side, medians shown:

| Workload | Before | After | Speedup |
|---|---:|---:|---:|
| 4,000,000 reads of `p.f199` on a 200-field record, via `rb vm` | 1.87 s | 1.66 s | **1.13×** (+11.2%) |

A single-read-per-iteration loop is dispatch-bound and measures as parity
(0.06 s both sides); the 40-reads-per-iteration workload is the one that exposes
the removed string hash. The base and optimized runs print the same result and
the emitted `.rbc` files are byte-identical.

## Tests added

| Test | Edge class covered |
|---|---|
| repeated_record_field_access_hits_the_inline_cache | monomorphic hit: 999 of 1000 reads hit, first read misses |
| edge_polymorphic_shapes_reuse_and_stay_correct | polymorphic loop: `x` at different indexes in two shapes stays correct, both cached |
| edge_mutated_shape_is_never_served_a_stale_value | mutated storage: reassigned/copy-on-write record is read correctly |
| edge_missing_field_still_yields_nothing_and_is_not_cached | missing/empty: missing field is `nothing` and never cached |
| edge_nested_record_access_caches_each_level | nesting: `tree.a.b.c` caches each of three levels |
| edge_singleton_and_boundary_fields_hit_in_order | singleton and boundary: one-field record and first/last fields of a three-field record |
| edge_duplicate_literal_keys_cache_the_surviving_field | duplicate keys: the surviving `x` from `{x: 1, x: 2}` is cached and read |
| property_on_a_non_object_keeps_the_runtime_error | failure/type mismatch: property on a number still fails with `RuntimeError: Cannot access property on non-object` |

Edge-case matrix:

| Row | Status |
|---|---|
| empty | covered by `edge_missing_field_still_yields_nothing_and_is_not_cached` (empty record) |
| singleton | covered by `edge_singleton_and_boundary_fields_hit_in_order` (one-field record) |
| boundary | covered by `edge_singleton_and_boundary_fields_hit_in_order` (field 0 and last field) |
| out_of_bounds | N/A — Redblue has no field removal or reorder, and every hit re-checks the key at the cached index, so an offset that moves is a miss rather than an out-of-range read |
| type_mismatch | covered by `property_on_a_non_object_keeps_the_runtime_error` |
| numeric_boundary | N/A — the cache stores offsets, not numeric values; no arithmetic changes |
| unicode | N/A — field names are ASCII identifiers in this grammar (non-ASCII keys are reachable only through indexing, which uses the untouched `INDEX` path) |
| nesting_recursion | covered by `edge_nested_record_access_caches_each_level` |
| duplicate_missing_keys | covered by `edge_duplicate_literal_keys_cache_the_surviving_field` and `edge_missing_field_still_yields_nothing_and_is_not_cached` |
| malformed_input | N/A — no lexer/parser/bytecode-format change; malformed programs fail before `LOAD_PROPERTY` |
| resource_limit | N/A — the cache table is a fixed 256 slots per VM and each site holds at most four shapes, so it cannot grow with program input |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 804 passed, 0 failed |
| cargo test --test phase_151_inline_cache_test | 8 passed, 0 failed |
| cargo test --test bytecode_vm_test | 86 passed, 0 failed |
| cargo test --test record_order_test | 25 passed, 0 failed |
| cargo test --test record_keys_values_test | 6 passed, 0 failed |
| cargo test --test phase_150_opt_test | 14 passed, 0 failed |

## Invariants touched

- None. Program-visible values, error kinds/messages, bytecode and `.rbc`
  format are unchanged; only the lookup path inside `LOAD_PROPERTY` changed.

## Known gaps / follow-ups

- Named-module member access (`Module.member`) compiles to a mangled global
  load, not `LOAD_PROPERTY`, so this phase's cache covers record/object field
  reads only. Module calls are already direct global lookups.
- Phase 173's planned hidden-class shape IDs would subsume the storage-pointer
  shape key used here; this phase deliberately keeps the smallest safe key.
