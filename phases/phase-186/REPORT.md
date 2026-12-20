# Phase 186 — Implement V8-Style Record Shapes (Hidden Classes) & Transition Trees

## What changed
| File | Lines | What |
|---|---|---|
| src/shape.rs | +221 | New interned shape registry: immutable ordered field layouts, explicit offsets, and per-shape transition tables from `ShapeId::EMPTY`; free functions `intern`, `transition`, `field_offset`, `keys`, `len` |
| src/value.rs | +133 −1 | `Fields` is now a struct wrapping the same `IndexMap` plus an `AtomicU32` cached `ShapeId`; mutable access marks the cache stale so offsets can never survive a layout change; `Clone`, `PartialEq`, `Debug`, `Deref`, `DerefMut`, `From<[(String, Value); N]>`, `From<IndexMap>`, `FromIterator` and `IntoIterator` preserve existing call sites |
| src/bytecode/vm.rs | +4 −7 | `LOAD_PROPERTY` inline cache keys on the shared `ShapeId` instead of the per-record storage pointer, so homogeneous records share cache entries |
| src/lib.rs | +2 | Register `pub mod shape` and re-export `ShapeId` |
| tests/record_shapes_test.rs | +203 | 9 integration tests for shape sharing, splitting, transitions, overwrite semantics, 10,000-record list and failure channel |
| tests/assertions_test.rs | +2 −2 | Construct `Fields` instead of raw `IndexMap` for `Value::record` |
| tests/record_keys_values_test.rs | +3 −3 | Same `Fields` migration for `Value::record` |
| tests/phase_153_cycle_collector_test.rs | +3 −3 | Captured scopes remain `IndexMap`, as the function-value contract requires |
| tests/phase_155_intrusive_rc_test.rs | +1 −1 | Same captured-scope type in the reuse test |
| src/interpreter.rs | +1 −1 | Test helper builds captured scope as `CapturedScope`, not a record `Fields` |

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
| edge_field_write_on_a_non_record_is_rejected | non-record field write returns `false` and leaves the value unchanged |
| edge_shaped_record_is_still_not_a_list | asserts a failure is produced: list-only builtin rejects a shaped record with `Error::Runtime` |

## Test matrix
| Row | Status |
|---|---|
| empty | covered — `ShapeId::EMPTY` for a new record; empty `Fields` shape |
| singleton | covered — one-field shape offset 0; single duplicate key collapses |
| boundary | covered — offset of first and last field; insertion-order split |
| out_of_bounds | N/A — shapes expose offsets only through interned keys; a missing key returns `None`, never an index |
| type_mismatch | covered — `edge_shaped_record_is_still_not_a_list` and non-record `set_field` rejection |
| numeric_boundary | N/A — a shape stores field names and `usize` offsets; no arithmetic on user numbers is introduced |
| unicode | N/A — field names are interned as opaque `String`s; existing record tests cover unicode values and names unchanged |
| nesting_recursion | covered — shape interning iterates the key list, not the value graph; nested record values are untouched |
| duplicate_missing_keys | covered — duplicate overwrite keeps shape/last value; missing key reads nothing and has no offset |
| malformed_input | N/A — shapes are built only from already-parsed record field maps; parser/literal malformation is unchanged |
| resource_limit | covered — 10,000 records share one descriptor; transition tables grow one entry per distinct `(shape, key)` transition |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 889 passed, 0 failed |
| cargo test --test record_shapes_test | 9 passed, 0 failed |
| cargo test --test record_keys_values_test --test assertions_test --test phase_151_inline_cache_test --test phase_153_cycle_collector_test --test phase_155_intrusive_rc_test --test record_order_test --test text_split_join_test | all passed, 0 failed (10 + 8 + 31 + 13 + 6 + 25 + 20) |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-186" | pass — preflight clean, 12 rust tests / 10 edge / 1 failure-asserting test |

## Invariants touched
- None. Field insertion order, record display, equality, duplicate-key semantics, `Value` variants and the language surface are unchanged.
- Records now answer an interned `ShapeId`; dynamic key addition transitions to a new shape and overwrites keep the current shape.

## Known gaps / follow-ups
- Shapes are interned process-wide and the registry is never pruned; shapes describe layouts, which are bounded by program key sequences and tiny, but a long-running host that synthesizes unbounded distinct key names would retain them for the process lifetime.
- The inline cache still stores the learned index beside the shape id; the shape offset is the authority the tests pin, and replacing the cache slot with a shape-only offset lookup can follow in a later optimization phase.
