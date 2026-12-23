# Phase 191 — Hot-loop counters and verified SSA/IR lowering skeleton

## What changed
| File | Lines | What |
|---|---|---|
| src/bytecode/ir.rs | +1245 (new) | Verified SSA/IR lowering skeleton: CFG block discovery, `Option` stack-depth analysis that skips unreachable blocks instead of assuming depth 0, phi insertion, core-opcode lowering, `LowerError` (including clean `UnsupportedOpcode` refusal with the real instruction offset and bounded-size `TooLarge` fallback), `verify_function` (block ids, unique definitions, phi predecessor counts, Cooper-Harvey-Kennedy dominance checked for every use including unreachable blocks, operand shapes, and a pre-allocation `value_count` bound against actual definition sites so malformed public IR cannot OOM the verifier). The instruction-count cap is checked before `block_starts`, and loop-variable `STORE` classification mirrors the VM: only a backward `JUMP` to a `STORE` immediately below `GET_ITER` / `GET_RANGE` (shared `loop_iterator_setup` rule), never a `JumpIfFalse` backedge |
| src/bytecode/mod.rs | +1 | Export `pub mod ir;` |
| src/bytecode/vm.rs | +354 −6 | Per-chunk invocation, per-block invocation and per-loop backedge counters; threshold-triggered one-shot lowering with fallback recording; `with_hot_loop_profiling` / `set_hot_loop_profiling` off mode skips profiling on the interpreter hot path; `with_hot_loop_threshold`, `set_hot_loop_threshold`, profile/lowering accessors; counters reset at run start; `format::loop_sites` (main) and the IR lowering's `loop_iterator_setup` agree on `GET_ITER`/`GET_RANGE` loop classification |
| tests/phase_191_hot_loop_ir_test.rs | +1056 (new) | 31 integration tests covering hot-loop lowering, threshold=0/1, zero-iteration loops, nested loops, unsupported-opcode fallback, oversized-block bounded fallback, malformed bytecode and stack-depth mismatch rejection, SSA phis/verifier dominance, oversized `value_count` rejection, unreachable-block skipping after `return`, profiling-off mode, repeat/for-each loops, execution equivalence, loop-variable store classification, per-run reset, block-id/position mismatch rejection, phi predecessor-input count rejection, function block invocations/backedges across calls, `u32::MAX` threshold boundary, empty-stack `SAY` rejection, and an empty source program |
| tests/repl_test.rs | +4 −3 | Update the phase-147 unterminated-block REPL test's unevaluated expression from `6 * 7` (`42`) to `111 * 111` (`12321`) so its `assert_stdout_lacks` marker does not collide with the `v0.42.0` banner after the phase-187 version bump |
| examples/phase_191_hot_loop_overhead.rs | +67 (new) | Reproducible timing harness for the profiling overhead figures in `docs/PERFORMANCE_HISTORY.md` |
| docs/PERFORMANCE_HISTORY.md | +39 | Phase-191 profiling overhead measured against the same post-phase build's profiling-off mode (explicitly not a pre-change baseline), labelled as overhead rather than speedup, with the checked-in reproduction example |

## Tests added
| Test | Edge class covered |
|---|---|
| hot_loop_triggers_verified_ir_lowering_at_threshold | boundary (backedges reach threshold; one lowering, no mutation) |
| edge_threshold_zero_disables_lowering_but_still_counts_backedges | boundary / threshold=0 disabled lowering mode |
| edge_zero_iteration_loops_never_reach_the_threshold | empty / zero-iteration loops (0 backedges, 0 lowerings) |
| unsupported_opcodes_fall_back_cleanly_to_the_vm_interpreter | failure asserted (`UnsupportedOpcode`), resource fallback without behavior change |
| edge_lowering_rejects_malformed_bytecode_cleanly | failure asserted: unsupported opcode, out-of-bounds jump, out-of-bounds constant, stack underflow |
| edge_ssa_lowering_builds_verified_phis_and_rejects_tampered_ir | nesting/merge (CFG phis) + failure asserted (verification rejects stale SSA use) |
| edge_empty_and_singleton_blocks_lower_without_values | empty and singleton blocks |
| edge_repeat_loop_backward_jump_counts_and_lowers | boundary (repeat post-test backward jump) |
| edge_for_each_loop_with_drop_lowers_cleanly | loop-setup (`GET_RANGE`) and `DROP` handling |
| edge_hot_loop_lowering_does_not_mutate_observable_execution | failure/error equivalence (division by zero same error and output) |
| edge_profile_counters_reset_at_the_start_of_each_run | state reset between runs |
| edge_lowering_rejects_stack_depth_mismatch_at_a_merge | failure asserted (`StackDepthMismatch`), malformed CFG merge |
| edge_threshold_one_lowers_on_a_single_backedge | boundary (threshold=1 lowers on exactly one backedge) |
| edge_nested_loops_are_profiled_and_lowered_independently | nesting (two loops in one block keep independent counters) |
| edge_oversized_hot_block_falls_back_within_bounded_work | resource limit (block past instruction cap falls back cleanly) |
| edge_block_count_limit_refuses_lowering_before_verification | resource limit (block past basic-block cap refused) |
| edge_verifier_rejects_a_use_not_dominated_by_its_definition | failure asserted (sibling-branch use fails dominance) |
| edge_verifier_rejects_value_count_above_definition_sites_without_allocating | resource limit (malformed `u32::MAX` `value_count` refused cleanly before allocation) |
| edge_dead_code_after_return_still_lowers_hot_loop | early `return` + dead `if` + hot loop still lowers (`LoopLowering::Lowered`) |
| edge_lowering_skips_unreachable_blocks_after_return | unreachable blocks after `return` emit no instructions and verify cleanly |
| edge_verifier_rejects_unreachable_use_without_dominator | failure asserted (unreachable block using another block's value fails dominance) |
| edge_hot_loop_profiling_off_skips_counters | profiling-off mode records no counters/lowerings and can be re-enabled |
| edge_backward_jump_if_false_to_store_is_not_a_loop_variable | malformed/CFG classification (`JumpIfFalse` backedge to `STORE` stays plain `Store`, never `StoreLoopVariable`) |
| edge_backward_jump_to_plain_store_is_not_a_loop_variable | malformed/CFG classification (backward `Jump` to `STORE` without `GET_ITER`/`GET_RANGE` stays plain `Store`) |
| edge_iterator_loop_store_is_classified_as_loop_variable | loop-setup classification (`STORE` below `GET_ITER` targeted by backward `Jump` is `StoreLoopVariable`) |
| edge_verifier_rejects_block_ids_not_matching_their_position | failure asserted (duplicate/misplaced block id) |
| edge_verifier_rejects_phi_with_missing_predecessor_input | failure asserted (phi input count does not match predecessors) |
| edge_function_chunk_invocations_are_counted_across_calls | nesting/recursion across user function calls, backedge totals, one lowering per loop |
| edge_threshold_u32_max_leaves_hot_loop_pending | numeric boundary (maximum threshold never lowers, counters still accumulate) |
| edge_manual_say_on_empty_stack_is_rejected | failure asserted (`StackUnderflow`), empty operand stack |
| edge_empty_source_program_profiles_without_loops | empty source program with no blocks to profile |

### Mandatory edge-case matrix
| Class | Status |
|---|---|
| empty | Covered — `edge_empty_and_singleton_blocks_lower_without_values` (empty block lowers to `Return(None)`), `edge_zero_iteration_loops_never_reach_the_threshold`, `edge_empty_source_program_profiles_without_loops` |
| singleton | Covered — `edge_empty_and_singleton_blocks_lower_without_values` (single `PUSH_CONST`) |
| boundary | Covered — threshold boundary at/after count in `hot_loop_triggers_verified_ir_lowering_at_threshold`, threshold=1 in `edge_threshold_one_lowers_on_a_single_backedge`, repeat loop in `edge_repeat_loop_backward_jump_counts_and_lowers` |
| out_of_bounds | Covered — jump target and constant index in `edge_lowering_rejects_malformed_bytecode_cleanly` |
| type_mismatch | N/A — lowering is static and does not evaluate values; VM execution type errors are unchanged and covered by existing VM suite |
| numeric_boundary | Covered — maximum `u32` threshold never lowers in `edge_threshold_u32_max_leaves_hot_loop_pending`; this phase adds no arithmetic operations or numeric fast paths, so VM numeric behavior is untouched |
| unicode | N/A — no text/lexer/string handling changed; counters are keyed by offsets and addresses |
| nesting_recursion | Covered — CFG merge/phi construction in `edge_ssa_lowering_builds_verified_phis_and_rejects_tampered_ir`, nested loops in `edge_nested_loops_are_profiled_and_lowered_independently`; cross-frame nesting covered by existing `bytecode_vm_test` suite (86 tests) |
| duplicate_missing_keys | N/A — no record/table lookup added; block profile map uses pointer/path keys with safe fallback |
| malformed_input | Covered — dead code after `return` in `edge_dead_code_after_return_still_lowers_hot_loop` and `edge_lowering_skips_unreachable_blocks_after_return`; `edge_lowering_rejects_malformed_bytecode_cleanly`, `edge_lowering_rejects_stack_depth_mismatch_at_a_merge`, `edge_manual_say_on_empty_stack_is_rejected`, and `unsupported_opcodes_fall_back_cleanly_to_the_vm_interpreter` |
| resource_limit | Covered — malformed jump/constant and stack underflow rejected cleanly, oversized instruction and basic-block counts refused with `LowerError::TooLarge` and recorded as `LoopLowering::Fallback`, malformed `IrFunction::value_count = u32::MAX` refused with `LowerError::Verification` before allocation in `edge_verifier_rejects_value_count_above_definition_sites_without_allocating`; profiler-off mode avoids hot-path counter overhead; VM iteration/step limits unchanged and covered by existing VM tests |

## Gates
Commands run in this review-fix round on the current tree. The full `cargo test --all-targets` gate was not run locally; the dispatcher runs the full gate after the agent finishes.

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1001 passed, 0 failed |
| cargo test --test phase_191_hot_loop_ir_test | 31 passed, 0 failed |
| cargo test --test repl_test | 123 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-191" | pass |

Review-fix note: resolved merge conflicts in `src/bytecode/vm.rs` and `docs/PERFORMANCE_HISTORY.md` keeping both main's phase-187 SRA work and phase-191 profiling/lowering work; `tests/unreviewed_work_ack_test.rs` now passes with main's acknowledgement of `43f0ee8` (no allowlist edit by this phase).

Round-4 note: fixed review findings — `lower_block` now rejects oversized instruction blocks before `block_starts`, and `loop_top_stores` now matches the VM's loop-variable rule (only a backward `JUMP` to a `STORE` immediately below `GET_ITER`/`GET_RANGE`, shared through `loop_iterator_setup`), pinned by three new regression tests.

Resume note: fixed the phase-147 REPL test's bare `42` marker, which collided with the v0.42.0 banner after the phase-187 version bump, by using the distinct product `111 * 111 = 12321`; added three phase-191 edge tests (`u32::MAX` threshold, empty-stack `SAY` rejection, empty source program) for a total of 31 tests in `tests/phase_191_hot_loop_ir_test.rs`.

Review-fix note (round 1): `stack_effect` now receives the instruction offset and reports it in `LowerError::UnsupportedOpcode` instead of hard-coding offset 0.

Review-fix note (round 2): reconciled the report with the landed diff and the gates actually run on this tree; no full-suite `cargo test` result is claimed here because the dispatcher runs the full gate after the agent finishes.

## Invariants touched
- None to language syntax/semantics. VM execution behavior is unchanged: lowering runs only after a block's loop backedge count reaches a configurable threshold (default 1000), emits only diagnostics/verification summaries, and falls back to the interpreter on unsupported opcodes or malformed IR without altering frames, stack, output, or errors.
- `BytecodeVm::run` clears per-run profiling/lowering state at start, matching existing per-run cache setup.
- Profiling can be disabled with `with_hot_loop_profiling(false)` / `set_hot_loop_profiling(false)` to remove per-invocation and per-backedge counter work from the interpreter hot path.
- `verify_function` now refuses a public `IrFunction::value_count` above the function's actual definition-site count before allocating the definitions table.

## Known gaps / follow-ups
- The lowered IR is verified but not yet executed by a backend; codegen/native execution remains follow-up work.
- Lowering is block-local per hot loop trigger; cross-block SSA (full function-level loop analysis) and phi simplification are not implemented yet.
- Unsupported opcodes (calls, records, lists, objects, etc.) always fall back to interpretation.
