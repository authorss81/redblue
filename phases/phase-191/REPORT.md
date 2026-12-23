# Phase 191 — Hot-loop counters and verified SSA/IR lowering skeleton

## What changed
| File | Lines | What |
|---|---|---|
| src/bytecode/ir.rs | +1084 | New verified SSA/IR lowering skeleton: CFG block discovery, stack-depth analysis, phi insertion, core-opcode lowering, `LowerError` (including clean `UnsupportedOpcode` refusal), and `verify_function` (block ids, unique definitions, phi predecessor counts, dominance, operand shapes) |
| src/bytecode/mod.rs | +1 | Export `pub mod ir;` |
| src/bytecode/vm.rs | +312 −6 | Per-chunk invocation, per-block invocation and per-loop backedge counters; threshold-triggered one-shot lowering with fallback recording; `with_hot_loop_threshold`, `set_hot_loop_threshold`, profile/lowering accessors; counters reset at run start |
| tests/phase_191_hot_loop_ir_test.rs | +408 | 11 integration tests covering hot-loop lowering, threshold=0, zero-iteration loops, unsupported-opcode fallback, malformed bytecode rejection, SSA phis/verifier, repeat/for-each loops, execution equivalence, and per-run reset |

## Tests added
| Test | Edge class covered |
|---|---|
| hot_loop_triggers_verified_ir_lowering_at_threshold | boundary (backedges reach threshold; one lowering, no mutation) |
| edge_threshold_zero_disables_lowering_but_still_counts_backedges | boundary / threshold=0 disabled mode |
| edge_zero_iteration_loops_never_reach_the_threshold | empty / zero-iteration loops (0 backedges, 0 lowerings) |
| unsupported_opcodes_fall_back_cleanly_to_the_vm_interpreter | failure asserted (`UnsupportedOpcode`), resource fallback without behavior change |
| edge_lowering_rejects_malformed_bytecode_cleanly | failure asserted: unsupported opcode, out-of-bounds jump, out-of-bounds constant, stack underflow |
| edge_ssa_lowering_builds_verified_phis_and_rejects_tampered_ir | nesting/merge (CFG phis) + failure asserted (verification rejects stale SSA use) |
| edge_empty_and_singleton_blocks_lower_without_values | empty and singleton blocks |
| edge_repeat_loop_backward_jump_counts_and_lowers | boundary (repeat post-test backward jump) |
| edge_for_each_loop_with_drop_lowers_cleanly | loop-setup (`GET_RANGE`) and `DROP` handling |
| edge_hot_loop_lowering_does_not_mutate_observable_execution | failure/error equivalence (division by zero same error and output) |
| edge_profile_counters_reset_at_the_start_of_each_run | state reset between runs |

### Mandatory edge-case matrix
| Class | Status |
|---|---|
| empty | Covered — `edge_empty_and_singleton_blocks_lower_without_values` (empty block lowers to `Return(None)`), `edge_zero_iteration_loops_never_reach_the_threshold` |
| singleton | Covered — `edge_empty_and_singleton_blocks_lower_without_values` (single `PUSH_CONST`) |
| boundary | Covered — threshold boundary at/after count in `hot_loop_triggers_verified_ir_lowering_at_threshold`, repeat loop in `edge_repeat_loop_backward_jump_counts_and_lowers` |
| out_of_bounds | Covered — jump target and constant index in `edge_lowering_rejects_malformed_bytecode_cleanly` |
| type_mismatch | N/A — lowering is static and does not evaluate values; VM execution type errors are unchanged and already covered by VM suite |
| numeric_boundary | N/A — this phase adds no arithmetic operations or numeric fast paths; VM numeric behavior untouched |
| unicode | N/A — no text/lexer/string handling changed; counters are keyed by offsets and addresses |
| nesting_recursion | Covered partially — CFG merge/phi construction in `edge_ssa_lowering_builds_verified_phis_and_rejects_tampered_ir`; cross-frame nesting covered by existing `bytecode_vm_test` suite (86 passed) |
| duplicate_missing_keys | N/A — no record/table lookup added; block profile map uses pointer/path keys with safe fallback |
| malformed_input | Covered — `edge_lowering_rejects_malformed_bytecode_cleanly` and `unsupported_opcodes_fall_back_cleanly_to_the_vm_interpreter` |
| resource_limit | Covered partially — malformed jump/constant and stack underflow rejected cleanly; VM iteration/step limits are unchanged and covered by existing VM tests |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 998 passed, 0 failed |
| cargo test --test phase_191_hot_loop_ir_test | 11 passed, 0 failed |
| cargo test --test bytecode_vm_test | 86 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-191" | pass |

## Invariants touched
- None to language syntax/semantics. VM execution behavior is unchanged: lowering runs only after a block's loop backedge count reaches a configurable threshold (default 1000), emits only diagnostics/verification summaries, and falls back to the interpreter on unsupported opcodes or malformed IR without altering frames, stack, output, or errors.
- `BytecodeVm::run` now clears per-run profiling/lowering state at start, matching existing per-run cache setup.

## Known gaps / follow-ups
- The lowered IR is verified but not yet executed by a backend; codegen/native execution remains follow-up work.
- Lowering is block-local per hot loop trigger; cross-block SSA (full function-level loop analysis) and phi simplification are not implemented yet.
- Unsupported opcodes (calls, records, lists, objects, etc.) always fall back to interpretation.
