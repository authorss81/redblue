# Phase 219 — Inline quiet-NaN-boxed Value

## What changed
| File | Lines | What |
|---|---|---|
| `src/value.rs` | extensive | Replaced `Value(Arc<ValueKind>)` with an 8-byte inline quiet-NaN-boxed `Value(u64)`: `Nothing`/`YesNo` reserved quiet-NaN tags, canonicalized NaN, raw non-NaN IEEE-754 floats, tagged heap pointer for `ValueKind` in `Arc<CycleCell>`. Added inline encoding/decoding fast paths, `heap_identity`, borrowed `kind_ref` for hot/borrow-sensitive paths, and adapted cycle collection, drop, equality, hashing, display and cfg(test) cycle tests to the tagged word. Also updated stale representation docs and stabilized the process-wide purple-buffer cycle tests against parallel-test root pollution. |
| `src/runtime.rs` | +− | Adapted owned list transformations to the new scalar/heap representation; `take`/`skip` inspect argument kinds without retaining cloned list handles, preserving in-place buffer reuse. Fixed `files.create_exclusive` optional content check so a present inline-scalar argument (e.g. `5`) is refused as non-text instead of being mistaken for a missing argument and treated as empty content. |
| `src/window.rs` | +− | Adapted `window.rs` to `kind_ref()` and fixed malformed-event validation so a present inline-scalar field (`kind`, `key`, `button`) is refused as the wrong type with its type name instead of being mistaken for a missing field. |
| `src/bytecode/vm.rs`, `src/interpreter.rs`, `src/channel.rs`, `src/ffi.rs`, `src/path.rs`, `src/parallel.rs`, `src/registry.rs`, `src/repl/mod.rs`, `src/repl/weight.rs`, `src/statistics.rs`, `src/stream.rs`, `src/tui.rs`, `src/upgrade.rs`, `src/window.rs`, `src/cli.rs`, `src/formats.rs`, `src/matrix.rs`, `src/package.rs`, `src/pattern.rs`, `src/stdlib.rs`, `src/repl/render.rs`, `src/bytecode/jit.rs` | +− | Adapted for owned `Value::kind()` snapshots and internal `kind_ref()` borrows, scalar inline values and heap-node identities without changing language semantics. |
| `src/value.rs` cfg(test) | +− | Serialized cycle tests against parallel incidental purple-root buffering and updated test helpers for the new heap-node/scalar split. |
| `tests/phase_219_nan_boxing_test.rs` | new | New dual-engine and allocation-counting acceptance suite for the inline scalar representation. |
| `tests/phase_149_allocation_test.rs` | +− | Updated the phase-149 construction probe: scalar construction now asserts zero allocations; heap list construction still asserts an allocation. |
| `tests/phase_149_value_size_test.rs`, `tests/phase_152_small_value_test.rs`, `tests/phase_153_cycle_collector_test.rs`, `tests/phase_155_intrusive_rc_test.rs`, `tests/phase_157_reuse_test.rs`, `tests/phase_158_purple_roots_test.rs`, `tests/phase_178_structural_equality_test.rs`, `tests/collections_test.rs`, `tests/module_system_test.rs`, `tests/stdlib_modules_test.rs`, `tests/random_builtin_test.rs`, `tests/matrix_test.rs`, `tests/text_utilities_test.rs`, `tests/bench/mod.rs`, `tests/common/vm.rs` | +− | Adapted callers to owned `ValueKind` payloads and heap-node identities; no assertions weakened or removed (only the superseded phase-149 assertion that scalar construction allocates was updated to the new zero-allocation contract). In `phase_155_intrusive_rc_test.rs`, the record `kind()` snapshot owns one handle to the record storage, so the test drops the original value before asserting the header reports the single remaining owner. |
| `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` | 1 | Marked `F-149-01` `[RESOLVED by phase-219]` with the inline NaN-boxing resolution and tests. |
| `docs/PERFORMANCE_HISTORY.md` | +56 | Appended Phase 219 allocation, same-machine benchmark, hardware and bytecode fixed-point results. |

## Tests added
| Test | Edge class covered |
|---|---|
| `edge_scalar_construction_is_allocation_free` | Zero allocations for `Number`/`YesNo`/`Nothing` construction and `from_kind`, `size_of::<Value>() == 8`, scalar kind round-trip for finite, NaN, `-0.0`, infinity and 53-bit integer values. |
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

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo check --lib` | pass |
| `cargo test` | 3978 passed, 0 failed |
| library unit suite (`--lib`) | 1,154 passed, 0 failed, 0 ignored |
| `cargo test --test phase_212_window_test` | 27 passed, 0 failed, 0 ignored |
| `cargo test --test phase_155_intrusive_rc_test` | 16 passed, 0 failed, 0 ignored |
| `cargo test --test phase_203_sysmon_core_test` | 6 passed, 0 failed, 0 ignored |
| `cargo test --test phase_219_nan_boxing_test` | 9 passed, 0 failed, 0 ignored |
| `cargo test --test phase_149_allocation_test` | 2 passed, 0 failed, 0 ignored |
| `cargo test --test phase_149_value_size_test` | 19 passed, 0 failed, 0 ignored |
| `cargo test --test phase_152_small_value_test` | 11 passed, 0 failed, 0 ignored |
| `cargo test --test phase_153_cycle_collector_test` | 31 passed, 0 failed, 0 ignored |
| `cargo test --test phase_157_reuse_test` | 29 passed, 0 failed, 0 ignored |
| `cargo test --test phase_158_purple_roots_test` | 5 passed, 0 failed, 0 ignored |
| `cargo test --test phase_178_structural_equality_test` | 17 passed, 0 failed, 0 ignored |
| `cargo test --test collections_test --test matrix_test --test module_system_test --test random_builtin_test --test stdlib_modules_test --test text_utilities_test` | 49 + 23 + 84 + 22 + 136 + 25 passed, 0 failed, 0 ignored |
| `rb compile` before/after bytecode fixed point | byte-identical `.rbc` (`cmp` exit 0) and matching runtime output |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-219"` | **PREFLIGHT CLEAN** — manifest/deps, report, diff hygiene, test policy all pass (preflight skips build-only checks) |

## Invariants touched
- `Value` remains one word (8 bytes on 64-bit targets), but inline scalars no longer allocate or dereference; `Number`, `YesNo`, `Nothing` semantics, `ValueKind` public enum variants, copy-on-write containers, iterative drop and cycle collection are preserved.
- `Value::kind()` now returns an owned `ValueKind` snapshot because inline scalars have no backing enum instance; borrow-sensitive code uses internal `kind_ref`/`with_kind`, and callers that need payload ownership match the owned snapshot. Public language syntax, error types and `.rb` extension are unchanged.
- `tests/phase_149_allocation_test.rs` updated only the superseded scalar-construction allocation assertion; no other test was deleted, skipped, ignored or weakened.

## Known gaps / follow-ups
- Full `cargo test` and differential/bootstrap corpus runs remain CI-only per the local execution speed discipline; all touched suites and the complete `--lib` suite were run locally.
- `docs/PERFORMANCE_HISTORY.md` records debug-build medians: tree-walker workloads improved 1.09×–1.20×, while JIT/AOT timings were mostly modest and `fib_24` was within run noise; no new runtime regression was observed.
