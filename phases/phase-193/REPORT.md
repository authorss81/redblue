# Phase 193 — OSR frame handoff and safe deoptimization bailout snapshots

## What changed
| File | Lines | What |
|---|---|---|
| src/bytecode/jit.rs | +772 −33 | Added public `DeoptReason`, `OsrEntry`, `DeoptSnapshot`, and `OsrOutcome`; preserved per-instruction SSA operand-stack layouts in compiled chunks; added `NativeProgram::run_osr` to enter a compiled block at a loop-header bytecode offset with seeded variable slots, loop counters and `initial_steps`; added `run_osr_tracked` and `steps_used` on both OSR outcomes so the VM synchronizes its step budget across native entry, bailout and completion (including error paths); added OSR region validation that rejects reachable-region reads of SSA values defined before the entry block; distinguished unsupported-entry `JitError::OsrUnsupported` (`UnsupportedOsr` label, `OSR entry unsupported:` message) from IR/runtime failures; reconstructed exact bindings, operand stack, output and loop iteration counts on guard failure; made native `ADD`/`SUB`/`MUL` fallback trampolines use an OSR-aware guarded runtime that requests deoptimization instead of executing the operation inside native code; emitted native entry-block dispatch from the fifth ABI argument; returned final bindings on normal OSR completion; and returns gathered native bindings/declared constants even when native execution faults so caught errors keep pre-fault mutations |
| src/bytecode/ir.rs | +16 −1 | Split lowering into `lower_block_with_stack_layout` so the JIT retains the SSA stack immediately before every bytecode instruction for deoptimization snapshots; `lower_block` keeps its existing public behavior |
| src/bytecode/vm.rs | +519 −10 | Added opt-in OSR state and public `set_osr_enabled`, `osr_entries`, `osr_bailouts`, `osr_completions`, `osr_deopts`, and `osr_rejections`; cached compiled OSR blocks per `(chunk, path)` and rejected loop sites per `(top, back_edge)` so unsupported headers or repeated backedges never recompile; restricted OSR entry to the top-level `main` frame with no local scope active so `DROP`-scoped function/catch/loop locals always stay in the interpreted VM; on hot-loop backedges entered native OSR with current VM bindings, loop counters and seeded step count, synchronizing iteration/step limits and writing used steps back on completion, deopt and error; propagate non-unsupported `run_osr` runtime/trap errors instead of silently retrying in the VM; on deopt, preserve emitted output and restore loop iteration counters before mutating bindings/stack/ip (recreating or rejecting unmatched non-zero loop counts) and resume at the snapshot bytecode offset without duplicating an iteration; on completion, apply final bindings and unwind the VM frame normally so outer `try`/`catch` handler stacks stay intact; and on native runtime/trap errors apply pre-fault bindings and merge declared constants before propagating the error |
| tests/phase_193_osr_deopt_test.rs | 918 lines | 20 differential and edge tests for OSR completion, repeated bailouts, overflow, nested `try`/`catch` frame preservation, single/zero-iteration loops, repeat/until loops, called-function scope skip, nested-loop caps, exact-boundary iteration caps, preheader bindings, Unicode locals, invalid OSR entries, VM-level `OsrUnsupported` fallback with cached rejection, distinct `UnsupportedOsr` label, step-budget parity across completion and deopt boundaries, function-frame parameter/loop shadowing parity, error-path output preservation, constant-flag preservation across OSR entry, and native-declared constants returned across deopt; plus 3 unit tests in `jit.rs`/`vm.rs` for region validation, missing loop-entry restoration, and error-path binding/constant preservation |

## Tests added
| Test | Edge class covered |
|---|---|
| osr_hot_loop_completes_with_vm_parity | Happy path: hot numeric loop enters OSR, completes natively, matches bytecode VM result/output |
| edge_zero_iteration_loop_never_enters_osr | Empty/zero-iteration loop never enters OSR |
| edge_single_iteration_loop_enters_osr_at_threshold_boundary | Singleton/boundary: one-iteration loop enters once at threshold 1 and completes |
| edge_repeated_bailouts_preserve_locals_and_iterations | Type mismatch / repeated deopt: mid-loop text arithmetic bails out repeatedly while preserving exact locals and loop iterations |
| edge_numeric_overflow_deopt_reconstructs_vm_frame | Numeric boundary: leaving the safe integer range bails out with `DeoptReason::NumericRange` and resumes via the VM |
| edge_osr_skips_nested_try_catch_function_frame_and_preserves_frames | Nesting/resource frames: a function called under nested active `try`/`catch` handlers stays in the interpreted VM and is caught by the innermost handler with no lost or duplicated frames |
| edge_unicode_text_locals_survive_repeated_bailouts | Unicode: accented and emoji text locals survive repeated text-add bailouts exactly |
| edge_osr_rejects_unknown_entry_offset | Failure asserted / out of bounds: unknown OSR entry offset is rejected with `InvalidIr` naming the offset |
| edge_repeat_until_loop_enters_osr_and_completes_with_vm_parity | Repeat/until loop enters OSR at threshold 1, completes natively with baseline result/output parity |
| edge_osr_skips_called_function_frames_and_returns_to_caller | Nesting/scope restriction: a called function's hot loop stays interpreted and returns the same result to its caller with zero OSR entries/bailouts/completions |
| edge_bailout_inside_nested_loop_preserves_iteration_caps | Nesting/resource limit: bailout inside a nested inner loop preserves output and fires the iteration cap at the same loop/point as the baseline |
| edge_osr_loop_cap_matches_baseline_at_boundary | Boundary/failure: `while` and `repeat` loops at exact and over `max_iterations` parity with the baseline VM, including `Error::Limit` message parity |
| edge_osr_loop_uses_preheader_bindings_without_zero_substitution | Preheader bindings: constants bound before the loop are used in condition/body without zero substitution and the loop completes natively |
| edge_osr_unsupported_header_falls_back_and_caches_rejection | Error path / caching: a non-zero-depth loop header yields `OsrUnsupported` through the VM, keeps interpreting with baseline parity, leaves `osr_entries()==0` and `osr_bailouts()==0`, and counts the cached rejection once |
| edge_osr_unsupported_error_label_is_distinct_from_invalid_ir | Failure asserted: `JitError::OsrUnsupported` reports the `UnsupportedOsr` label and an `OSR entry unsupported:` message |
| edge_osr_step_limit_matches_baseline_across_budget_boundaries | Resource limit / step synchronization: numeric completion and deopt programs match baseline result and output for every `max_steps` in `1..=120`, while entering OSR for at least one budget |
| edge_osr_skips_function_frame_parameters_and_loop_shadowing | Scope/shadowing: a called function with loop-shadowing parameters produces baseline-identical result/output and never enters OSR |
| edge_osr_region_rejects_value_defined_before_entry_block (jit.rs unit) | Failure asserted: reachable OSR region rejects SSA values defined before the entry block with `InvalidIr` |
| edge_restore_osr_loop_iterations_recreates_missing_entry (vm.rs unit) | Resource/state: deopt restore recreates a missing non-zero loop entry from its site, rejects an unmatched non-zero count, and leaves earlier loop counts untouched when a restore is rejected |
| edge_osr_error_preserves_output_emitted_natively_before_limit | Resource limit / output preservation: lines printed after native OSR entry survive a step-limit error with baseline parity |
| edge_osr_preserves_constant_bindings_across_native_entry | Type/constant state: a constant declared before OSR entry still refuses native assignment with baseline message parity |
| edge_osr_returns_native_declared_constant_after_deopt | Constant state across bailout: a constant declared natively is returned on deopt and still refuses later VM assignment |
| edge_osr_error_preserves_native_bindings_and_constants (vm.rs unit) | Failure asserted / constant state: a native runtime error leaves natively mutated bindings and natively declared constants synchronized into the VM without counting a deopt bailout |

### Mandatory edge-case matrix
| Class | Status |
|---|---|
| empty | Covered — `edge_zero_iteration_loop_never_enters_osr` verifies no OSR entry/bailout/completion for a loop that never runs its backedge |
| singleton | Covered — `edge_single_iteration_loop_enters_osr_at_threshold_boundary` verifies the exact threshold-1 single backedge entry and completion |
| boundary | Covered — `edge_single_iteration_loop_enters_osr_at_threshold_boundary` covers the OSR threshold boundary; `edge_osr_loop_cap_matches_baseline_at_boundary` covers the exact/over `max_iterations` boundary; `edge_numeric_overflow_deopt_reconstructs_vm_frame` covers safe-integer range boundary |
| out_of_bounds | Covered — `edge_osr_rejects_unknown_entry_offset` rejects an entry offset with no matching basic block |
| type_mismatch | Covered — `edge_repeated_bailouts_preserve_locals_and_iterations` forces `DeoptReason::TypeMismatch` mid-loop while preserving locals and loop iterations |
| numeric_boundary | Covered — `edge_numeric_overflow_deopt_reconstructs_vm_frame` crosses the exact `±2^53` range and reports `DeoptReason::NumericRange` |
| unicode | Covered — `edge_unicode_text_locals_survive_repeated_bailouts` preserves `é`/emoji locals across boolean/text deopt bailouts |
| nesting_recursion | Covered — `edge_osr_skips_nested_try_catch_function_frame_and_preserves_frames` has nested active `try`/`catch` handlers; `edge_bailout_inside_nested_loop_preserves_iteration_caps` exercises nested loops; `edge_osr_skips_called_function_frames_and_returns_to_caller` and `edge_osr_skips_function_frame_parameters_and_loop_shadowing` verify non-root frames stay interpreted under the top-level scope restriction; OSR supports only lowered non-iterator loops so direct iterator-loop OSR is intentionally not entered |
| duplicate_missing_keys | N/A — the supported lowered IR has no record/object construction or keyed access; duplicate constant/record-key behavior is unchanged from phase 192 |
| malformed_input | Covered — `edge_osr_rejects_unknown_entry_offset` exercises the public OSR entry validation failure path; `edge_osr_unsupported_header_falls_back_and_caches_rejection` and `edge_osr_unsupported_error_label_is_distinct_from_invalid_ir` exercise the VM-level unsupported-entry fallback and distinct label/message; `edge_osr_region_rejects_value_defined_before_entry_block` rejects malformed cross-entry value use; existing malformed-IR lowering fallback remains unchanged |
| resource_limit | Covered — `edge_bailout_inside_nested_loop_preserves_iteration_caps` and `edge_osr_loop_cap_matches_baseline_at_boundary` verify iteration cap parity and error propagation; `edge_osr_step_limit_matches_baseline_across_budget_boundaries` verifies step-budget parity across OSR completion and deopt; `edge_restore_osr_loop_iterations_recreates_missing_entry` verifies loop counters survive deopt restoration |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | pass (1013 passed, 0 failed) |
| cargo test --test phase_193_osr_deopt_test | pass (20 passed, 0 failed) |
| cargo test --test phase_192_native_jit_test | pass (28 passed, 0 failed) |
| cargo test --test phase_191_hot_loop_ir_test | pass (31 passed, 0 failed) |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-193" | pass (preflight clean) |

## Invariants touched
- OSR is opt-in via `BytecodeVm::set_osr_enabled(true)` and disabled by default, so existing VM execution behavior is unchanged.
- Native JIT execution outside OSR retains existing arithmetic fast paths and runtime fallbacks; guarded deoptimization only activates when `RuntimeState::osr_mode` is set, leaving phase-192 native/portable differential behavior intact.
- Deoptimization never re-executes the loop iteration that already completed: the snapshot resumes at the exact failing bytecode instruction with the pre-instruction operand stack and synchronized locals/loop counters.
- Outer VM frames and `try`/`catch` handler stacks are never discarded by OSR entry; completion unwinds the same VM frame normally.
- OSR entry validates reachable-region SSA definitions and propagates runtime/trap failures instead of silently re-running native faults in the bytecode VM.

## Known gaps / follow-ups
- OSR entry is restricted to the top-level `main` frame with no local scope active, mirroring the native subset's flat binding slots and no-op `DropBinding`: loops inside called functions, catch bodies and iterator/loop-turn local scopes stay in the interpreted VM until scoped slots and `DROP` are represented in the native binding table.
- OSR entry targets source-lowered non-iterator loops (`while`/`repeat`) whose blocks fit the phase-191 verified IR subset; iterator loops (`for each`/`for ... from`), calls, lists, records, and blocks containing `try`/`catch` inside the hot block itself fall back to the bytecode VM rather than compiling natively.
- The native fast path only needs explicit deopt guards for arithmetic `ADD`/`SUB`/`MUL`; other operations either remain in the existing trampoline path or are unsupported by lowering.
