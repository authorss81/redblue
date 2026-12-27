# Phase 168 — Cooperative fiber primitives

## What changed
| File | Lines | What |
|---|---|---|
| src/fiber.rs | +611 | Shared `fiber` module name, hidden `Value::object` handle marker backed by a per-program side table keyed by opaque fixed-width tags (no id or token encoded in the object name), side-table cleanup when finished tombstones evict, fallible id allocation that refuses exhaustion instead of reusing `usize::MAX`, non-consuming bounded `FinishedFibers` tombstones, `MAX_LIVE_FIBERS` / `MAX_FIBER_STACK_BYTES`, shared error messages (including nested-driver yield refusal), and unit tests for forged, cross-VM, field-mutated, exhausted-id, evicted-marker, and repeated-lookup handles |
| src/lib.rs | +1 | Registers the internal `fiber` module |
| src/analyzer.rs | +4 −1 | Accepts the primitive `fiber` module through the shared module-name predicate while keeping declared `module fiber` and unknown-module checks intact; omitted modules remain a runtime profile refusal |
| src/stdlib.rs | +16 −1 | Keeps `fiber` out of the public module tables (unique runtime primitive), adds `profile_binds_module`, and makes `profile_module_error` refuse `fiber` under the `core` profile in both engines |
| src/interpreter.rs | +463 −11 | Tree-walking `fiber.spawn` / `fiber.yield` / `fiber.resume`: isolated worker stacks capped at `MAX_FIBER_STACK_BYTES` with scaled call depth, bounded live fibers, per-program side-table handles that cannot leak a process counter or resolve cross-VM, dropped worker tasks on completion, cumulative output-budget charging across yields, deterministic blocking yields, shared-state snapshots carrying the shared `max_steps` budget, nested catch/finally/module-import yield refusal, `core`-profile gating before `fiber.*` dispatch, non-consuming finished tombstones, and opaque object-type inspection for internal markers |
| src/bytecode/vm.rs | +393 −10 | Bytecode VM fiber tasks backed by suspended VM instances: live-fiber cap, per-program side-table handles, dropped task VMs on completion, yield-frame resume delivery, cumulative output-budget charging across yields, snapshots carrying the shared `max_steps` budget, nested-driver yield refusal via drive depth, `core`-profile gating before `fiber.*` dispatch, id-exhaustion refusal, and non-consuming finished tombstones |
| src/repl/mod.rs | +69 | Treats fiber handle marker objects as opaque in `.dir`/`.types` inspection so the internal allocation tag never appears in session output, and tests `.dir`, `.types`, and `.mem` determinism across two sessions |
| tests/phase_168_fiber_test.rs | +1050 | Restored/corrected fiber coverage plus cross-engine edge tests for shadowing, caps, output limits, forged/mutated handles, analyzer/profile refusals, arity/error paths, post-yield failure, nested spawns, shared step budgets, nested-driver yield refusal, map-callback yields, repeated finished refusals, zero-argument resume, sibling-fiber independence, opaque deterministic marker inspection, and explicit failure assertions |
| SURVEY.md | +1 −1 | Re-anchored the `regex_builtin` citation from `src/stdlib.rs:2422` to `src/stdlib.rs:2437` after the stdlib line shift from this phase |
| phases/phase-168/REPORT.md | +75 | Phase evidence report |

## Tests added
| Test | Edge class covered |
|---|---|
| fibers_interleave_deterministically_and_preserve_locals | Deterministic interleaving and per-fiber local state |
| edge_resuming_finished_fiber_is_refused | Finished-state refusal, including no-yield completion, after finished task is dropped |
| edge_nested_yields_preserve_outer_and_inner_frames | Nested yields through ordinary calls and resume-value delivery |
| edge_unhandled_fiber_error_propagates_to_joiner_as_runtime_error | Caught and uncaught worker runtime failures |
| edge_bounded_stack_limit_in_fiber_is_catchable | Recursion limit inside a fiber becomes a catchable `Limit` |
| edge_yield_outside_fiber_and_bad_handles_are_refused | Yield outside fiber, non-function spawn, numeric/record/forged-handle resume refusals |
| edge_empty_yield_and_unicode_values_survive_resume | No-argument yield (`nothing`) and Unicode resume values |
| edge_fiber_arity_and_unknown_members_are_refused | Spawn/yield/resume arity wording and unknown module member errors |
| edge_declared_fiber_module_takes_precedence | Program-declared `module fiber` shadows primitive `fiber.spawn` in both engines and analyzes as a bound module |
| edge_analyzer_accepts_primitive_fiber_and_refuses_unknown_modules | Analyzer accepts the `fiber` receiver exemption and still refuses another unknown module receiver |
| edge_fiber_output_interleaves_with_resume_order | Worker `say` output ordering across resume/yield boundaries |
| edge_fiber_handle_display_is_deterministic_across_vms | Handle printing does not leak process-wide allocation counters |
| edge_fiber_output_limit_across_yields | Joiner's running `MAX_OUTPUT_BYTES` budget is charged across yields, drops the overflowing line, and raises a catchable `Limit` error |
| edge_readable_marker_cannot_retarget_a_handle | Mutating a copied marker object's fields cannot retarget a handle to another fiber |
| edge_many_unresumed_fibers_are_bounded | Discarding handles in a loop stops cleanly at `MAX_LIVE_FIBERS` with a catchable `Limit` error |
| edge_fiber_global_updates_are_visible_between_resumes | Global snapshot visibility in both directions between resumes |
| edge_fiber_error_after_yield_finishes_the_fiber | A fiber that errors after a yield is remembered as finished and refused on later resumes |
| edge_fiber_payloads_and_nested_spawns_keep_local_state | Nested spawn shares the live budget and preserves outer/inner locals with Unicode payloads |
| edge_fiber_spawn_type_and_resume_arity_failures_are_errors | Explicit `is_err()` failure assertion for non-function spawn plus extra-resume-argument refusal |
| edge_fiber_worker_steps_are_charged_to_shared_budget | Worker statements consume the same `max_steps` budget as the joiner in both engines |
| edge_repeated_fiber_spawns_share_one_step_budget | Repeated spawn→resume fibers cannot reset the program's shared step budget |
| edge_yield_inside_catch_and_finally_is_refused_in_both_engines | Yield inside nested catch/finally drivers is a catchable runtime refusal in both engines |
| edge_yield_inside_imported_module_is_refused_in_both_engines | Yield inside an imported module's load driver is refused identically in both engines |
| edge_fiber_is_refused_by_core_profile_in_both_engines | `core` profile withholds `fiber.*` in both engines and through the full run pipeline; `full` permits it |
| edge_finished_fiber_refusal_survives_repeated_resume_attempts | Repeated resumes of a finished handle keep reporting the finished refusal |
| edge_fiber_yield_inside_higher_order_map_resumes_both_engines | Frame-driven higher-order `map` callbacks suspend and resume yields identically in both engines |
| fiber::tests::edge_fiber_id_allocation_refuses_exhaustion_instead_of_reusing_id | Unit: id allocation returns `None` at exhaustion instead of reusing `usize::MAX` |
| fiber::tests::edge_finished_fiber_tombstones_survive_lookups_until_evicted | Unit: repeated lookups keep tombstones until bounded FIFO eviction |
| fiber::tests::edge_forged_fiber_handle_records_are_refused | Unit: numeric field, unrelated object marker, and a marker tag never minted by the program are refused |
| fiber::tests::edge_fiber_handle_is_scoped_to_its_vm | Unit: handles resolve only in their owning VM namespace |
| fiber::tests::edge_mutating_a_marker_field_cannot_retarget_a_handle | Unit: marker fields are writable but the opaque marker's side-table identity still resolves the original fiber |
| interpreter::tests::edge_a_fiber_handle_from_another_vm_is_refused | Unit: tree-walking VM refuses a handle minted by another VM |
| bytecode::vm::explicit_limits_tests::edge_a_fiber_handle_from_another_vm_is_refused | Unit: bytecode VM refuses a handle minted by another VM |
| edge_fiber_resume_without_handle_is_a_catchable_error | Explicit `is_err()` failure assertion for zero-argument `fiber.resume()` in both engines |
| edge_fiber_finished_handles_do_not_affect_sibling_fibers | Finishing one fiber does not disturb a sibling's suspended frame |
| edge_fiber_yield_arity_error_inside_worker_reaches_joiner | Arity failure inside a worker propagates to the joiner as a catchable error |
| edge_fiber_marker_inspection_output_is_opaque_and_deterministic | Marker `type_of`, display, `to_text`, and JSON output stay opaque and identical across programs |
| fiber::tests::edge_finished_tombstone_eviction_releases_its_marker_mapping | Unit: evicting a finished tombstone also releases its side-table marker mapping |
| repl::tests::environment_map::edge_fiber_handle_inspection_does_not_leak_the_marker_name | REPL `.dir` / `.types` / `.mem` outputs are marker-free and identical across two sessions |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1025 passed, 0 failed, 0 ignored |
| cargo test --test phase_168_fiber_test | 30 passed, 0 failed, 0 ignored |
| cargo test --test stdlib_gap_survey_test | 6 passed, 0 failed |
| cargo test --test stdlib_profile_test | 19 passed, 0 failed |
| cargo test --test stdlib_module_names_test | 24 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-168" | PREFLIGHT CLEAN — manifest, dependencies, diff hygiene, test policy pass; fmt/examples and cargo test skipped by preflight; report-honesty warns only that the stale /tmp/test.log count (4933) exceeds this targeted lib run count (1025) |

## Invariants touched
- No `Value` variants or language invariants changed; fiber handles use a hidden record field carrying an unforgeable `Value::object` marker.
- Fiber handle ids live in a per-program side table keyed by an opaque fixed-width marker tag; handles cannot be forged in source, the tag encodes no id/token layout, and a handle from another VM does not resolve.
- User-visible inspection (`type_of`, display, JSON, REPL `.dir` / `.types`) treats fiber marker objects as opaque and never prints the internal marker tag.
- `fiber` is accepted as a runtime/analyzer module receiver; existing declared modules of the same name still take precedence.
- Worker failures are surfaced at the joiner's resume call as catchable runtime/limit failures.
- Live fibers are bounded at 16; finished tasks/threads/VM clones are dropped immediately, with a bounded non-consuming tombstone retaining the "finished" refusal until evicted.
- Fiber worker steps count against the program's shared `max_steps` budget across spawns and yields; `fiber.yield` is refused inside nested catch/finally/imported-module drivers; `fiber.*` is a `full`-profile capability withheld by `core`; id exhaustion is a `Limit` error.

## Test matrix coverage
- empty: covered by `edge_empty_yield_and_unicode_values_survive_resume` (no-argument yield produces `nothing`) and the empty resume value path.
- singleton: covered by `edge_fiber_error_after_yield_finishes_the_fiber` and `edge_many_unresumed_fibers_are_bounded` (single fiber lifecycle, 16-live cap).
- boundary: covered by `edge_bounded_stack_limit_in_fiber_is_catchable` and `edge_many_unresumed_fibers_are_bounded` (exact cap boundary at 16).
- out_of_bounds: covered by `edge_resuming_finished_fiber_is_refused` and `edge_yield_outside_fiber_and_bad_handles_are_refused`.
- type_mismatch: covered by `edge_fiber_spawn_type_and_resume_arity_failures_are_errors` (non-function spawn) and `edge_yield_outside_fiber_and_bad_handles_are_refused` (numeric/record/forged handles).
- numeric_boundary: N/A — fibers do not perform arithmetic; the worker's `1 / 0` error path is covered in `edge_unhandled_fiber_error_propagates_to_joiner_as_runtime_error`.
- unicode: covered by `edge_empty_yield_and_unicode_values_survive_resume` and `edge_fiber_payloads_and_nested_spawns_keep_local_state`.
- nesting_recursion: covered by `edge_nested_yields_preserve_outer_and_inner_frames`, `edge_bounded_stack_limit_in_fiber_is_catchable`, and `edge_fiber_payloads_and_nested_spawns_keep_local_state`.
- duplicate_missing_keys: covered by `edge_fiber_arity_and_unknown_members_are_refused` (unknown `fiber` members) and forged-handle checks.
- malformed_input: covered by `edge_fiber_arity_and_unknown_members_are_refused` and `edge_yield_outside_fiber_and_bad_handles_are_refused` (bad arity, bad handles).
- resource_limit: covered by `edge_many_unresumed_fibers_are_bounded`, `edge_bounded_stack_limit_in_fiber_is_catchable`, `edge_fiber_output_limit_across_yields`, `edge_fiber_worker_steps_are_charged_to_shared_budget`, and `edge_repeated_fiber_spawns_share_one_step_budget`.
- profile/security: covered by `edge_fiber_is_refused_by_core_profile_in_both_engines` and the nested-driver yield refusal tests.

## Known gaps / follow-ups
- `fiber` is intentionally an internal core primitive and is not listed in the public `src/stdlib.rs` module tables or `SPEC.md` documentation; exposing it as documented stdlib surface is a follow-up.
- The tree-walking engine uses one blocked OS worker thread per live fiber (capped at 16 with a capped stack), while the bytecode VM suspends in-VM instances; both maintain single-active deterministic interleaving.
