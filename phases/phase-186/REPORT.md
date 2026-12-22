# Phase 186 — Implement V8-Style Record Shapes (Hidden Classes) & Transition Trees

## What changed
| File | Lines | What |
|---|---|---|
| src/shape.rs | +375 | New interned shape registry: immutable ordered field layouts, explicit offsets, and per-shape transition tables from `ShapeId::EMPTY`; `intern_iter`, `intern_unique_iter` (skips the duplicate-key parent scan for already-unique map keys), `transition_new`, `field_offset`, `keys`, `len`; bounded at `MAX_SHAPES` with `ShapeId::OVERFLOW` |
| src/value.rs | +159 −1 | `Fields` is now a struct wrapping the `IndexMap` plus an `AtomicU32` cached `ShapeId`; `DerefMut` marks the cache stale so offsets cannot survive a layout change; `insert` advances the cached shape by one transition on a new key and keeps it on overwrite; `queue_scope` takes the underlying `IndexMap` so records (`Fields`) and captured scopes compare through the same walk |
| src/bytecode/vm.rs | +17 | `LOAD_PROPERTY` inline cache keys on the shared `ShapeId` instead of the per-record storage pointer |
| src/lib.rs | +6 | Register `pub mod shape`, re-export `ShapeId` and `CapturedScope`; resolve merge with main keeping `runtime::{ArenaScope, ArenaSlice, RegionArena}` and `shape::ShapeId` |
| src/runtime.rs | +3 −1 | `queue_hash_field_tasks` takes the underlying `IndexMap` (deref-coerced from `Fields`) so captured scopes hash through the same task walk after main split `CapturedScope` from `Fields` |
| src/interpreter.rs | +2 −1 | Captured scope test helper builds `CapturedScope` rather than a record `Fields` |
| tests/record_shapes_test.rs | +375 | 14 integration tests covering shape sharing, splitting, transitions, overwrite semantics, `DerefMut` invalidation, bytecode inline-cache hits across shared shapes, cache miss/re-learn on a grown record, overflow degradation, 10,000-record list and failure channels |
| tests/record_shapes_overflow_test.rs | +35 | Registry saturation bound isolated in its own test binary so `MAX_SHAPES` overflow cannot poison sibling tests sharing the process-wide registry |
| tests/assertions_test.rs | +4 −2 | Build `Fields` for `Value::record` |
| tests/record_keys_values_test.rs | +6 −3 | Build `Fields` for `Value::record` |
| tests/phase_153_cycle_collector_test.rs | +6 −3 | Captured scopes remain `CapturedScope` |
| tests/phase_155_intrusive_rc_test.rs | +2 −1 | Captured scope type in the reuse test |
| tests/phase_158_purple_roots_test.rs | +9 −5 | `closure_capturing` takes `CapturedScope`; `self_cycle` builds a captured scope |
| tests/phase_178_structural_equality_test.rs | +13 −6 | Closure helpers build `CapturedScope` instead of record `Fields`; capture-scope equality test builds scopes |
| docs/PERFORMANCE_HISTORY.md | +49 | Phase 186 optimization record; merge conflict resolved keeping both main's Phase 157 entry and the Phase 186 entry |

## Tests added
| Test | Edge class covered |
|---|---|
| test_matching_insertion_order_shares_one_shape | records with matching key order share one interned `ShapeId` and offsets |
| edge_shape_splits_when_the_insertion_order_differs | shape splitting: same keys in a different order are a different layout |
| edge_dynamic_key_addition_transitions_without_stale_offsets | transition table growth, existing offsets stable, overwrite keeps shape |
| edge_set_field_transitions_and_keeps_existing_offsets | copy-on-write `Value::set_field` transition and overwrite |
| edge_ten_thousand_records_share_one_shape | 10,000-record list collapses to exactly one shape |
| edge_duplicate_key_overwrite_keeps_the_shape_and_the_last_value | duplicate-key overwrite takes last value, keeps one field and one offset |
| edge_missing_field_reads_nothing_and_has_no_offset | missing key has no offset; documented `nothing` read preserved |
| edge_record_growth_keeps_the_shape_registry_bounded | resource limit in isolated binary: registry stops interning at `MAX_SHAPES` and answers `OVERFLOW` |
| edge_grown_record_still_reports_list_failure_cleanly | asserts a failure is produced: list-only builtin rejects a grown shaped record with `Error::Runtime` |
| edge_field_write_on_a_non_record_is_rejected | non-record field write returns `false` and leaves the value unchanged; `Fields::insert` advances the cached shape and preserves offsets; grown-record reads through the bytecode cache keep exact values |
| edge_shaped_record_is_still_not_a_list | asserts a failure is produced: a populated shaped record reports exact `ShapeId` offsets/keys/length; list-only builtin rejects it with `Error::Runtime` |
| edge_property_cache_hits_across_records_sharing_one_shape | one bytecode `r.x` site reads six distinct records with the same layout, hits after one miss, and returns the exact sum |
| edge_property_cache_follows_a_grown_record | same bytecode `r.x` site reads before and after `set r.y to 2`; the grown shape forces a miss/re-learn and the next read hits with the right value |
| edge_deref_mut_invalidates_the_cached_shape | mutating `Fields` through `DerefMut` (`shift_remove`) changes `shape_id()`, drops the removed field's offset, and updates the surviving field's offset |
| edge_overflow_shape_degrades_without_poisoning_the_registry | `ShapeId::OVERFLOW` answers no offset/empty keys/zero length, stays overflow on transition, and later interning still succeeds |

## Test matrix
| Row | Status |
|---|---|
| empty | covered — `ShapeId::EMPTY` for a new record; empty `Fields` shape |
| singleton | covered — one-field shape offset 0; single duplicate key collapses |
| boundary | covered — offset of first and last field; insertion-order split |
| out_of_bounds | N/A — shapes expose offsets only through interned keys; a missing key returns `None`, never an index |
| type_mismatch | covered — `edge_shaped_record_is_still_not_a_list`, `edge_grown_record_still_reports_list_failure_cleanly`, non-record `set_field` rejection |
| numeric_boundary | N/A — a shape stores field names and `usize` offsets; no arithmetic on user numbers is introduced |
| unicode | N/A — field names are interned as opaque `String`s; existing record tests cover unicode values and names unchanged |
| nesting_recursion | covered — shape interning iterates the key list, not the value graph; nested record values are untouched |
| duplicate_missing_keys | covered — duplicate overwrite keeps shape/last value; missing key reads nothing and has no offset |
| malformed_input | N/A — shapes are built only from already-parsed record field maps; parser/literal malformation is unchanged |
| resource_limit | covered — 10,000 records share one descriptor; registry bound answered by `edge_record_growth_keeps_the_shape_registry_bounded`; transition tables grow one entry per distinct `(shape, key)` transition |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 994 passed, 0 failed |
| cargo test --test record_shapes_test | 14 passed, 0 failed |
| cargo test --test record_shapes_overflow_test | 1 passed, 0 failed |
| cargo test --test phase_158_purple_roots_test | 5 passed, 0 failed |
| cargo test --test phase_178_structural_equality_test | 17 passed, 0 failed |
| cargo test --test record_keys_values_test | 6 passed, 0 failed |
| cargo test --test assertions_test | 10 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-186" | pass — PREFLIGHT CLEAN, 18 rust tests / 16 edge / 3 failure-asserting tests |

## Invariants touched
- None. Field insertion order, record display, equality, duplicate-key semantics, `Value` variants and the language surface are unchanged.
- Records now answer an interned `ShapeId`; dynamic key addition transitions to a new shape and overwrites keep the current shape.

## Known gaps / follow-ups
- Shapes are interned process-wide; the registry is bounded at `MAX_SHAPES` and answers `ShapeId::OVERFLOW` past the bound, so distinct synthetic layouts do not grow memory without limit.
- The inline cache still stores the learned index beside the shape id; the shape offset is the authority the tests pin, and replacing the cache slot with a shape-only offset lookup can follow in a later optimization phase.
