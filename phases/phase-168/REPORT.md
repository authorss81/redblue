# Phase 168 — Cooperative fiber primitives

## What changed
| File | Lines | What |
|---|---|---|
| src/fiber.rs | +269 | Shared `fiber` module name, hidden `Value::object` handle marker, per-VM handle namespace token, bounded `FinishedFibers` tombstones, `MAX_LIVE_FIBERS` / `MAX_FIBER_STACK_BYTES`, shared error messages, and unit tests for forged, cross-VM, and field-mutated handles |
| src/lib.rs | +1 | Registers the internal `fiber` module |
| src/analyzer.rs | +3 −1 | Accepts the primitive `fiber` module as a receiver while keeping declared `module fiber` and unknown-module checks intact |
| src/interpreter.rs | +376 −4 | Tree-walking `fiber.spawn` / `fiber.yield` / `fiber.resume`: isolated worker stacks capped at `MAX_FIBER_STACK_BYTES` with scaled call depth, bounded live fibers, per-VM deterministic ids/handles, dropped worker tasks on completion, cumulative output-budget charging across yields, deterministic blocking yields, and shared-state snapshots |
| src/bytecode/vm.rs | +324 −7 | Bytecode VM fiber tasks backed by suspended VM instances: live-fiber cap, per-VM handle ids/tokens, dropped task VMs on completion, yield-frame resume delivery, cumulative output-budget charging across yields, and snapshot synchronization |
| tests/phase_168_fiber_test.rs | +339 −32 | Corrected malformed committed WIP tests and expectations; added cross-engine shadowing, cap, output-limit, forged/mutated-handle, analyzer, and arity/error edge tests |
| phases/phase-168/REPORT.md | +43 | Phase evidence report |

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
| fiber::tests::edge_forged_fiber_handle_records_are_refused | Unit: numeric field, unrelated object marker, and truncated marker names are refused |
| fiber::tests::edge_fiber_handle_is_scoped_to_its_vm | Unit: handles resolve only in their owning VM namespace |
| fiber::tests::edge_mutating_a_marker_field_cannot_retarget_a_handle | Unit: marker fields are writable but the opaque marker name still carries the original identity |
| interpreter::tests::edge_a_fiber_handle_from_another_vm_is_refused | Unit: tree-walking VM refuses a handle minted by another VM |
| bytecode::vm::explicit_limits_tests::edge_a_fiber_handle_from_another_vm_is_refused | Unit: bytecode VM refuses a handle minted by another VM |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1021 passed, 0 failed, 0 ignored |
| cargo test --test phase_168_fiber_test | 16 passed, 0 failed, 0 ignored |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-168" | preflight clean (manifest, dependencies, diff hygiene, test policy); fmt/examples skipped by preflight; report-honesty warning only against a stale `/tmp/test.log` full-suite count |

## Invariants touched
- No `Value` variants or language invariants changed; fiber handles use a hidden record field carrying an unforgeable `Value::object` marker.
- Fiber handle ids are per-VM deterministic; the hidden object marker also carries a VM namespace token so handles cannot be forged in source or replayed in another VM.
- `fiber` is accepted as a runtime/analyzer module receiver; existing declared modules of the same name still take precedence.
- Worker failures are surfaced at the joiner's resume call as catchable runtime/limit failures.
- Live fibers are bounded at 16; finished tasks/threads/VM clones are dropped immediately, with a bounded tombstone retaining the "finished" refusal.

## Known gaps / follow-ups
- `fiber` is not yet listed in `src/stdlib.rs` module tables or `SPEC.md` documentation; adding it to the public stdlib docs surface is a follow-up.
- The tree-walking engine uses one blocked OS worker thread per live fiber (capped at 16 with a capped stack), while the bytecode VM suspends in-VM instances; both maintain single-active deterministic interleaving.
