# Phase 219 — Inline quiet-NaN-boxed Value

## What changed
| File | Lines | What |
|---|---|---|
| `src/value.rs` | extensive | Replaced `Value(Arc<ValueKind>)` with an 8-byte inline quiet-NaN-boxed `Value(u64, PhantomData<Arc<CycleCell>>)`: `Nothing`/`YesNo` reserved quiet-NaN tags, canonicalized NaN, raw non-NaN IEEE-754 floats, tagged heap pointer for `ValueKind` in `Arc<CycleCell>`. Added inline encoding/decoding fast paths, `heap_identity`, borrowed `kind_ref` for hot/borrow-sensitive paths, and adapted cycle collection, drop, equality, hashing, display and cfg(test) cycle tests to the tagged word. Also updated stale representation docs and stabilized the process-wide purple-buffer cycle tests against parallel-test root pollution. Review hardening: the node type's alignment is checked at compile time (an 8-byte node takes the direct path; any other address falls back to the side table); the zero-sized `PhantomData<Arc<CycleCell>>` marker ties `Value`'s auto traits to the cell; `KindMut` keeps inline scalars in an inline scratch variant instead of re-encoding them as heap tags; `value_identity` is heap-only and panics clearly on inline scalars; `step_eq` compares borrowed kinds without cloning owned snapshots. Review hardening: `type_name`, `is_truthy`, `Debug`/`Display` and hot interpreter/VM/channel/runtime/stdlib paths borrow kinds via `kind_ref`/`with_kind`/`as_*` accessors instead of cloning owned `ValueKind` snapshots (including heap-text introspection, equality mixed-kind scans, indexing, sorting, hashing, JSON and text builtins). Review round 1: removed the release-active 51-bit/alignment address asserts that could abort on high-mapped hosts; direct `TAG_HEAP` packing is used only when the address fits, and high/unpackable addresses are stored behind `TAG_HEAP_INDIRECT` as a 48-bit index into a side table retained only on such hosts (released on `CycleCell::drop` and `into_inner`). Review round 2: direct-encoded node drops now skip the side-table lock by checking that their address fits the inline payload (unless a test-forced low address is live); the indirect-side-table tests assert slot occupancy/count changes unconditionally, cover slot reuse rebinding and release, and unregister fabricated addresses through a panic-safe RAII guard. |
| `src/runtime.rs` | +− | Adapted owned list transformations to the new scalar/heap representation; `take`/`skip` inspect argument kinds without retaining cloned list handles, preserving in-place buffer reuse. Fixed `files.create_exclusive` optional content check so a present inline-scalar argument (e.g. `5`) is refused as non-text instead of being mistaken for a missing argument and treated as empty content. Fixed `random_range` arity dispatch so a present non-number bound is refused instead of being conflated with a missing argument by the `as_number()` conversion. |
| `src/window.rs` | +− | Adapted `window.rs` to `kind_ref()` and fixed malformed-event validation so a present inline-scalar field (`kind`, `key`, `button`) is refused as the wrong type with its type name instead of being mistaken for a missing field. |
| `src/bytecode/vm.rs`, `src/interpreter.rs`, `src/channel.rs`, `src/ffi.rs`, `src/path.rs`, `src/parallel.rs`, `src/registry.rs`, `src/repl/mod.rs`, `src/repl/weight.rs`, `src/statistics.rs`, `src/stream.rs`, `src/tui.rs`, `src/upgrade.rs`, `src/window.rs`, `src/cli.rs`, `src/formats.rs`, `src/matrix.rs`, `src/package.rs`, `src/pattern.rs`, `src/stdlib.rs`, `src/repl/render.rs`, `src/bytecode/jit.rs` | +− | Adapted for owned `Value::kind()` snapshots and internal `kind_ref()` borrows, scalar inline values and heap-node identities without changing language semantics. |
| `src/value.rs` cfg(test) | +− | Serialized cycle tests against parallel incidental purple-root buffering and updated test helpers for the new heap-node/scalar split. |
| `tests/phase_219_nan_boxing_test.rs` | new | New dual-engine and allocation-counting acceptance suite for the inline scalar representation. |
| `SURVEY.md` | 1 | Re-anchored the `regex_builtin` citation to `src/stdlib.rs:2470` (`fn regex_builtin(`) after the phase-219 edits shifted the implementation. |
| `tests/phase_149_allocation_test.rs` | +− | Updated the phase-149 construction probe: scalar construction now asserts zero allocations; heap list construction asserts exactly one shared-node allocation (using an allocation-free `Vec::new()` input so the `vec!` buffer cannot confound the count). |
| `tests/stdlib_gap_survey_test.rs` | +− | Added citation-definition regression tests that drive the full regex-entry-to-definition path, pinning SURVEY.md's regex evidence citation to `fn regex_builtin` and rejecting drifted/line-0 citations through mutated survey entries. |
| `tests/phase_149_value_size_test.rs`, `tests/phase_152_small_value_test.rs`, `tests/phase_153_cycle_collector_test.rs`, `tests/phase_155_intrusive_rc_test.rs`, `tests/phase_157_reuse_test.rs`, `tests/phase_158_purple_roots_test.rs`, `tests/phase_178_structural_equality_test.rs`, `tests/collections_test.rs`, `tests/module_system_test.rs`, `tests/stdlib_modules_test.rs`, `tests/random_builtin_test.rs`, `tests/matrix_test.rs`, `tests/text_utilities_test.rs`, `tests/bench/mod.rs`, `tests/common/vm.rs` | +− | Adapted callers to owned `ValueKind` payloads and heap-node identities; no assertions weakened or removed (only the superseded phase-149 assertion that scalar construction allocates was updated to the new zero-allocation contract). In `phase_155_intrusive_rc_test.rs`, the record `kind()` snapshot owns one handle to the record storage, so the test drops the original value before asserting the header reports the single remaining owner. |
| `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` | 1 | Marked `F-149-01` `[RESOLVED by phase-219]` with the inline NaN-boxing resolution and tests. |
| `docs/PERFORMANCE_HISTORY.md` | +56 | Appended Phase 219 allocation, same-machine benchmark, hardware and bytecode fixed-point results. |

## Tests added
| Test | Edge class covered |
|---|---|
| `edge_scalar_construction_is_allocation_free` | Zero allocations for `Number`/`YesNo`/`Nothing` construction and `from_kind`, `size_of::<Value>() == 8`, scalar kind round-trip for finite, NaN, `-0.0`, infinity and 53-bit integer values. |
| `edge_heap_text_introspection_is_allocation_free` | Heap-text `type_name`/`is_truthy` borrow the stored variant with zero allocations (including empty text). |
| `edge_nan_is_canonicalized_and_never_equal_to_itself` | NaN payload canonicalization (quiet, payloaded, signalling, negative), NaN non-equality with itself and clones, non-collision with tags and zero. |
| `edge_negative_zero_and_infinities_keep_exact_bits` | Exact hold of `-0.0` sign bit, `-0.0 == 0.0` equality, subnormals, extreme finite values and ±Infinity. |
| `edge_53_bit_integers_and_boundaries_are_exact` | Exact 53-bit integer boundary, precision loss past it, `i64`/`i32` boundaries, and identical arithmetic results on both engines. |
| `edge_scalar_semantics_agree_on_both_engines` | Both tree-walker and bytecode VM preserve `-0.0` bits, zero equality, IEEE-754 rounding and produce the same division-by-zero failure. |
| `failure_guarded_number_refuses_non_finite` | Failure assertion: `Value::number` refuses NaN and ±Infinity with `Err`; accepts `-0.0` and the 53-bit boundary. |
| Updated `edge_constructing_a_scalar_does_not_allocate_the_handle` | Updated phase-149 contract: scalar construction allocates zero times while heap-backed list construction still allocates. |
| `edge_create_exclusive_rejects_inline_scalar_content_on_both_engines` | Regression edge case: inline scalar content (`5`, `yes`, `nothing`) is a present non-text argument and is refused identically on both engines without creating a file. |
| `failure_create_exclusive_refuses_numeric_content_without_creating_file` | Failure assertion: numeric content yields a `Runtime` error naming "content must be text" and leaves no file on disk. |
| `edge_create_exclusive_accepts_missing_and_text_content_on_both_engines` | Boundary cases: omitted content, empty text content, and text content all create successfully on both engines. |
| `edge_kind_snapshot_owns_one_container_handle_until_dropped` | Kind snapshot ownership: header counts the value plus snapshot, drops to one after the value is dropped. |
| `edge_multiple_kind_snapshots_count_each_owner_exactly` | Multiple kind snapshots each count as an owner and release in order. |
| `failure_shared_record_refuses_mutation_while_kind_snapshot_lives` | Failure assertion: `Shared::try_get_mut` returns a named shared-ownership error while a snapshot is live and succeeds after release. |
| `edge_normalize_event_rejects_inline_scalar_text_fields_by_type_name` | Regression edge case: inline scalar `kind`, `key` and `button` fields are refused with their type name rather than mistaken for missing fields. |
| `failure_missing_event_field_differs_from_present_inline_scalar` | Failure assertion: a missing `kind` reports "requires a text `kind` field" while a numeric `kind` reports "must be text, not a number". |
| `edge_normalize_event_accepts_text_fields_with_inline_scalar_coordinates` | Valid pointer event with text fields and inline scalar coordinates normalises correctly. |
| `edge_heap_pointer_encoding_rejects_unaligned_and_oversized_addresses` | Boundary: aligned in-range addresses pack directly; unaligned and >51-bit addresses are rejected from the direct inline payload instead of corrupting the tag. |
| `edge_high_heap_addresses_use_the_indirect_side_table_without_panicking` | Platform/host address: an address above 51 bits routes through `TAG_HEAP_INDIRECT`, round-trips through the side table, balances the live count, and releases its slot; fabricated registration is removed by a panic-safe guard. |
| `edge_indirect_heap_slot_reuse_rebinds_the_lookup_to_the_new_node` | Fallback slot reuse: releasing a slot and registering another indirect node reuses the index, rebinds lookup to the new address, drops the old address from the reverse map, and keeps the live count balanced. |
| `edge_indirect_heap_values_round_trip_and_release_their_slot` | Fallback lifecycle: forced-indirect heap values unconditionally occupy a side-table slot, clone/read/drop, and consume through `into_kind` while releasing that slot exactly once and balancing the live count (including a duplicate-release no-op check). |
| `edge_value_identity_requires_a_heap_allocation` | Failure assertion: `value_identity` panics for `Number`/`YesNo`/`Nothing` inline scalars; shared clones share an identity while independent heap values differ. |
| `edge_heap_value_crosses_threads_with_shared_node` | Auto-trait check: `Value: Send + Sync` and a shared record moves across a thread boundary while the original remains usable. |
| `edge_kind_mut_and_append_keep_inline_scalars_inline` | Edge/boundary: inline scalar `kind_mut` reads/writes and refused `append`/`set_field` allocate zero nodes and keep `heap_identity() == None`; mutating a scalar to a heap kind promotes it cleanly. |
| `edge_random_range_refuses_wrong_typed_bounds_in_either_position` | Type mismatch: a wrong-typed bound in first, second or single position is refused as a Runtime error rather than read as a missing argument. |
| `edge_random_range_keeps_its_default_and_partial_argument_forms` | Empty/singleton/boundary: no-argument default, one-argument upper bound and equal two-argument range remain unchanged. |
| `failure_random_range_names_the_builtin_for_a_wrong_typed_bound` | Failure assertion: refused bounds produce a named Runtime error containing the builtin name and "requires numbers". |
| `edge_regex_citation_points_to_the_regex_builtin_definition` | Citation drift regression: SURVEY.md's regex evidence citation must resolve to `fn regex_builtin`. |
| `edge_definition_citation_checker_accepts_the_actual_definition_line` | Boundary: a mutated survey entry citing the definition line is accepted through the full regex-entry citation path. |
| `failure_definition_citation_checker_rejects_drifted_or_zero_lines` | Failure assertion: mutated survey entries citing an inner match arm or line 0 are both rejected with diagnostics. |

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo check --lib` | pass |
| `cargo test` | Not run locally (full suite is CI-only per local execution discipline; CI is the authority) |
| library unit suite (`--lib`) | pass (1,161 tests, 0 failed, 0 ignored) |
| `cargo test --test random_builtin_test` | pass (25 tests, 0 failed, 0 ignored) |
| `cargo test --test phase_212_window_test` | pass (27 tests, 0 failed, 0 ignored) |
| `cargo test --test phase_155_intrusive_rc_test` | pass (16 tests, 0 failed, 0 ignored) |
| `cargo test --test phase_203_sysmon_core_test` | pass (6 tests, 0 failed, 0 ignored) |
| `cargo test --test phase_219_nan_boxing_test` | pass (11 tests, 0 failed, 0 ignored) |
| `cargo test --test collections_test --test data_formats_test --test pattern_matching_test --test phase_178_structural_equality_test --test text_utilities_test --test numeric_edge_test --test phase_214_numeric_list_test` | pass (49 + 20 + 23 + 17 + 25 + 8 + 19 tests, 0 failed, 0 ignored) |
| `cargo test --test phase_149_allocation_test` | pass (2 tests, 0 failed, 0 ignored) |
| `cargo test --test phase_149_value_size_test` | pass (19 tests, 0 failed, 0 ignored) |
| `cargo test --test phase_152_small_value_test` | pass (11 tests, 0 failed, 0 ignored) |
| `cargo test --test phase_153_cycle_collector_test` | pass (31 tests, 0 failed, 0 ignored) |
| `cargo test --test phase_157_reuse_test` | pass (29 tests, 0 failed, 0 ignored) |
| `cargo test --test phase_158_purple_roots_test` | pass (5 tests, 0 failed, 0 ignored) |
| `cargo test --test phase_178_structural_equality_test` | pass (17 tests, 0 failed, 0 ignored) |
| `cargo test --test stdlib_gap_survey_test` | pass (9 tests, 0 failed, 0 ignored) |
| `cargo test --test collections_test --test matrix_test --test module_system_test --test random_builtin_test --test stdlib_modules_test --test text_utilities_test` | pass (49 + 23 + 84 + 22 + 136 + 25 tests, 0 failed, 0 ignored) |
| `rb compile` before/after bytecode fixed point | byte-identical `.rbc` (`cmp` exit 0) and matching runtime output |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-219"` | **PREFLIGHT CLEAN** — manifest/deps, report, diff hygiene, test policy all pass (preflight skips build-only checks) |

## Invariants touched
- `Value` remains one word (8 bytes on 64-bit targets), but inline scalars no longer allocate or dereference; `Number`, `YesNo`, `Nothing` semantics, `ValueKind` public enum variants, copy-on-write containers, iterative drop and cycle collection are preserved.
- `Value::kind()` now returns an owned `ValueKind` snapshot because inline scalars have no backing enum instance; borrow-sensitive code uses internal `kind_ref`/`with_kind`, and callers that need payload ownership match the owned snapshot. Public language syntax, error types and `.rb` extension are unchanged.
- `tests/phase_149_allocation_test.rs` updated only the superseded scalar-construction allocation assertion; no other test was deleted, skipped, ignored or weakened.

## Known gaps / follow-ups
- Full `cargo test` and differential/bootstrap corpus runs remain CI-only per the local execution speed discipline; all touched suites and the complete `--lib` suite were run locally.
- `docs/PERFORMANCE_HISTORY.md` records debug-build medians: tree-walker workloads improved 1.09×–1.20×, while JIT/AOT timings were mostly modest and `fib_24` was within run noise; no new runtime regression was observed.
