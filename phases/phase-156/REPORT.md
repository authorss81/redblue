# Phase 156 — Implement Scope-Based Deterministic Drop Insertion in Bytecode Compiler

## What changed
| File | Lines | What |
|---|---|---|
| src/bytecode/codegen.rs | +180 | `insert_drops()`: after a function/method parameter, a catch variable, or a loop-owned variable is read for the last time in its block, emit `DROP` at that boundary. Jump/`might fail` targets are rewritten through the insertion map; a target naming a drop boundary lands *on* the inserted drop so every path through the boundary releases the binding. A drop never moves across a nested declaration or the end of a protected region, never splits a consecutive `STORE` run, and never leaves the loop it belongs to; the containment check runs after the `STORE`-run extension so that extension cannot carry a drop across a loop boundary. A parameter last read inside another loop is explicitly skipped (pinned by `edge_a_parameter_read_inside_a_loop_is_not_dropped_inside_it`). |
| src/bytecode/opcode.rs | +13 | `Opcode::Drop` at byte 50, with name/operand metadata and a table entry. |
| src/bytecode/vm.rs | +23 | `Opcode::Drop` execution: `drop_binding` removes the innermost local binding with that name and notes the value for the cycle collector; a name only a global holds is left alone. Automatic collection uses the scaled cadence. |
| src/value.rs | +97 | Adaptive collection cadence: the next pass interval scales with the last collected live-node count, so a large live graph is not walked every 1,024 steps; the stride is thread-local so one thread's large graph cannot inflate another's cadence; includes the cadence-scaling and per-thread edge tests. |
| src/interpreter.rs | +2 | Tree-walking engine uses the same adaptive collection cadence as the bytecode VM. |
| src/bytecode/format.rs | +6 | `FORMAT_VERSION` stays 6; the version comment records that `DROP` is an additive byte-50 instruction. |
| bootstrap/compiler.rb | +221 | The same drop-insertion pass in the self-hosted compiler, emitting the same byte 50 and the same version word (6) as the Rust compiler. |
| tests/phase_156_drop_insertion_test.rs | +869 | Phase tests: loop-variable drop position, early-return parameter drop, break/`skip` parity with the tree engine, closure capture after drop (including `DROP` position relative to `DEF_FUNCTION` and `CALL`), malformed `DROP` operands (missing and non-text constants), protected try-region barrier, nested loops, catch-variable drop with try/catch parity, explicit conservative no-drop for a parameter read inside another loop, a parameter drop waiting for a consecutive `STORE` run (both a single `set` and a multiple assignment), a multiple assignment at the top of a loop body combined with the loop boundary, a break that precedes the last-use drop still releasing the loop variable, a branch targeting a boundary where a `DROP` is inserted landing on the drop, and a `might fail` guard whose recovery is shifted by an inserted drop with an actually-throwing try body behind it. |
| tests/bytecode_test.rs | +10 | Instruction-sequence expectations gained the `DROP` the compiler now emits; the opcode table test now ends at `DROP` (byte 50). |
| docs/BYTECODE.md | +8 | Documents `DROP` at byte 50 and why the additive byte did not bump the version. |
| NATIVE.md | +4/−4 | Citations follow the shifted `format.rs` lines; the `.rbc` version it names is 6. |

### Resumed attempt
The previous attempt bumped `FORMAT_VERSION` 6 → 7, which the pre-existing
`tests/typed_catch_test.rs:923` pins to 6 (`the format version is unchanged`,
added by phase-149). That assertion is an existing contract, not a claim this
phase may re-scope, so the version word stays 6 and `DROP` is documented as an
additive byte 50: no file written before it can contain one, and a build older
than this one reads the version as 6 and refuses the instruction as unknown.
`docs/BYTECODE.md`, `NATIVE.md` and `bootstrap/compiler.rb` were returned to
version 6 to match. The resume removed the scratch benchmark probe
`tests/zz_tmp_bench.rs`, which was not phase work and made `cargo test` fail.

## Tests added
| Test | Edge class covered |
|---|---|
| edge_a_loop_variable_drops_after_its_last_use_before_the_turn_ends | loop boundary / last-use position before the back edge |
| edge_a_parameter_drops_before_an_early_return | early return control flow |
| edge_break_and_skip_keep_the_same_answer_on_both_engines | break/`skip` parity with the tree engine |
| edge_a_closure_capture_still_sees_a_dropped_loop_variable | closure capture / nesting; pins `DROP` after `DEF_FUNCTION` and before `CALL` |
| edge_a_drop_naming_a_missing_constant_is_a_clean_error | malformed input / failure path (asserts an error, not a panic) |
| edge_catch_variable_drops_after_last_use_and_try_catch_matches_tree | try/catch unwind path and catch binding drop |
| edge_a_drop_naming_a_non_text_constant_is_a_clean_error | type mismatch / failure path (a `DROP` operand that names a number constant is a `Runtime` error) |
| edge_a_drop_never_lands_inside_a_protected_try_region | boundary / try-catch barrier: drop is placed after `END_TRY_MARKER` |
| edge_nested_loops_drop_each_variable_before_its_own_back_edge | nesting: each loop's variable drops before its own back edge, parity with tree engine |
| edge_a_parameter_read_inside_a_loop_is_not_dropped_inside_it | conservative loop-scope skip: loop variable still drops, parameter last read inside another loop is explicitly not dropped, parity with tree engine |
| edge_a_parameter_drop_waits_for_a_consecutive_store_run | `STORE`-run boundary: a drop follows the whole store run for a single `set` and a multiple assignment, with tree/bytecode output parity |
| edge_might_fail_target_is_rewritten_when_a_drop_moves_its_recovery | `MightFail` target rewriting / try body that actually throws while a parameter drop sits at the `END_TRY` boundary; asserts the guard lands on the shifted `nothing` recovery and tree/bytecode parity |
| edge_a_branch_target_at_a_drop_boundary_lands_on_the_drop | branch-target rewriting: a `JumpIfFalse` targeting a boundary where a `DROP` is inserted lands on the drop so every path releases the parameter, with tree/bytecode output parity |
| edge_a_store_run_at_a_loop_boundary_keeps_drops_inside_the_loop | `STORE`-run boundary combined with a loop: a multiple assignment at the top of a loop body keeps the loop variable's drop after the run and before the back edge, a parameter read inside the loop is not dropped there, and both engines agree |
| edge_a_loop_variable_drops_on_the_break_path | break control flow: a break before the loop variable's last-use drop still releases the loop's own value and restores the shadowed outer binding on both engines |
| edge_collection_cadence_scales_with_the_live_graph (src/value.rs) | resource boundary: empty graph keeps base cadence, large graph stretches it, overflow saturates |
| edge_collection_stride_is_per_thread (src/value.rs) | concurrency: another thread's large live graph cannot stretch this thread's cadence |

## Edge-case matrix
| Row | Covered / N/A + why |
|---|---|
| empty | N/A: the pass reasons about instruction positions, not values; an empty block has no candidate and `insert_drops` returns before touching it. |
| singleton | covered by the loop test (a one-element list still drops before the back edge) and by the parameter test. |
| boundary | covered: drop is placed at `last_use + 1`, never at 0; a target equal to a boundary where a drop is inserted is mapped to the first drop at that boundary, and a target equal to `code.len()` lands on the trailing drop (if any) rather than past it. |
| out_of_bounds | covered by `edge_a_drop_naming_a_missing_constant_is_a_clean_error`: a `DROP` operand past the constant pool is a `Runtime` error, not an index panic. |
| type_mismatch | covered by `edge_a_drop_naming_a_non_text_constant_is_a_clean_error`: a `DROP` operand that names a number constant is refused with a `Runtime` error rather than coerced. |
| numeric_boundary | N/A: no arithmetic is added; loop counters and `0/0` behaviour are unchanged (differential parity tests still pass). |
| unicode | N/A: the pass uses constant indices, not text comparison; Unicode names behave as before because `drop_binding` looks up the same decoded constant the loader uses. |
| nesting_recursion | covered by `edge_nested_loops_drop_each_variable_before_its_own_back_edge` (nested loops), `edge_a_closure_capture_still_sees_a_dropped_loop_variable` (nested function inside a loop), and the nested-declaration barrier. |
| duplicate_missing_keys | N/A: bindings are name-indexed scopes, not records; a missing local is a no-op by design (a global of that name is left alone). |
| malformed_input | covered by the missing-constant `DROP` test (decoded operand that names nothing). |
| resource_limit | covered in effect: the drop releases the loop turn's value before the next turn, which is the point of the change; step budget and call-depth guards are untouched. |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test | not run this round — the dispatcher runs the full gate after this round |
| cargo test --lib | 842 passed, 0 failed |
| cargo test --test phase_156_drop_insertion_test | 15 passed, 0 failed |
| cargo test --test bytecode_test --test might_fail_test | 94 passed, 0 failed (51 + 43) |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-156" | PREFLIGHT CLEAN |

## Invariants touched
- Bytecode instruction set gained `DROP` at byte 50. `FORMAT_VERSION` is unchanged at 6; no byte value already written changed meaning.
- No language syntax, `Value` variant, or `Error` variant changes. The tree-walking engine's observable behaviour is unchanged (only the collection cadence scales), and the bytecode engine produces the same output and the same errors as before (differential parity tests pass).

## Known gaps / follow-ups
- Drop insertion is conservative: `set`-bound locals are not dropped early because a name may resolve to a global at run time, and modules/object bodies own no bindings this pass may release. A parameter last read inside a loop that is not its own loop is skipped rather than moved past the loop, because a drop inside the loop would make the next turn read a stale outer binding; `edge_a_parameter_read_inside_a_loop_is_not_dropped_inside_it` pins that explicit no-drop. A slot-resolved compiler is where a complete liveness pass belongs; recorded here rather than smuggled into this phase.
- `DROP` is a no-op for a name no local scope holds, so an over-eager future insertion cannot corrupt a global, but it also cannot be detected as a bug by output alone; the malformed-operand test is the only failure channel.
- A loop variable's last-use `DROP` sits before the back edge, so a `break` (or falling out of a sequence loop) that leaves before executing it does not run that instruction. The binding is still released on that path: `BytecodeVm::leave_loop` truncates the loop's iteration scope and restores any outer binding the loop body shadowed. Emitting an extra exit-boundary `DROP` would run *after* that restore and could remove the outer binding, so none is emitted; `edge_a_loop_variable_drops_on_the_break_path` pins the release and restoration on both engines.
