# Phase 156 — Implement Scope-Based Deterministic Drop Insertion in Bytecode Compiler

## What changed
| File | Lines | What |
|---|---|---|
| src/bytecode/codegen.rs | +236 | `insert_drops()`: after a function/method parameter, a catch variable, or a loop-owned variable is read for the last time in its block, emit `DROP` at that boundary. The last-use scan includes name-indexed `CALL` operands and the receiver prefix of dotted `CALL_METHOD` operands, because both resolve against the local scope without a preceding `LOAD`; treating them as uses keeps a function-valued parameter alive through `f(...)` and an object parameter alive through `obj.method()`. Jump/`might fail` targets are rewritten through the insertion map; a target naming a drop boundary lands *on* the inserted drop so every path through the boundary releases the binding. A drop never moves across a nested declaration or the end of a protected region, never splits a consecutive `STORE` run, and never leaves the loop it belongs to; the containment check runs after the `STORE`-run extension so that extension cannot carry a drop across a loop boundary. A loop variable whose last use is inside its own loop is skipped when a later barrier pushes the boundary past the back edge, because past the back edge `leave_loop` has truncated the iteration scope and a `DROP` there would remove the outer binding the loop shadowed (pinned by `edge_a_nested_helper_disables_an_earlier_loop_variable_drop`); a last use that itself comes after the loop reads the post-loop binding and keeps its release. A parameter last read inside another loop is explicitly skipped (pinned by `edge_a_parameter_read_inside_a_loop_is_not_dropped_inside_it`). The block-wide barrier is conservatively kept as a documented degradation for blocks that declare a later nested helper. |
| src/bytecode/opcode.rs | +13 | `Opcode::Drop` at byte 50, with name/operand metadata and a table entry. |
| src/bytecode/vm.rs | +21 | `Opcode::Drop` execution: `drop_binding` removes the innermost local binding with that name and notes the value for the cycle collector; a name only a global holds is left alone. |
| src/bytecode/format.rs | +10/−2 | `FORMAT_VERSION` is 7; the version comment records that version 7 added `DROP` at byte 50, moved the version word with the addition as every instruction added since version 3 did, and that an unknown opcode refusal names the format version (`unknown opcode byte <n> in bytecode format version <v>`). |
| bootstrap/compiler.rb | +394/−7 | The same drop-insertion pass in the self-hosted compiler, emitting the same byte 50 and the same version word (7) as the Rust compiler. Its last-use scan also treats `CALL` (29) and the receiver prefix of dotted `CALL_METHOD` (30) as references, matching stage 1; the loop-containment check runs *after* the `STORE`-run extension and skips a loop variable whose boundary escaped its loop exactly as `src/bytecode/codegen.rs` does; the parser and codegen also accept multiple assignment so the store-run selfhost parity case can be compiled by both stages, and both malformed forms report at the comma's or offending name's line with stage 1's wording. |
| tests/phase_156_drop_insertion_test.rs | +1212 | Phase tests: loop-variable drop position, early-return parameter drop, break/`skip` parity with the tree engine, closure capture after drop (including `DROP` position relative to `DEF_FUNCTION` and `CALL`), malformed `DROP` operands (missing and non-text constants), protected try-region barrier, nested loops, catch-variable drop with try/catch parity, explicit conservative no-drop for a parameter read inside another loop, a nested helper that disables an earlier loop variable's drop, a parameter drop waiting for a consecutive `STORE` run (both a single `set` and a multiple assignment), a multiple assignment at the top of a loop body combined with the loop boundary, a break that precedes the last-use drop still releasing the loop variable, a branch targeting a boundary where a `DROP` is inserted landing on the drop, a `might fail` guard whose recovery is shifted by an inserted drop with an actually-throwing try body behind it, a function-valued parameter called by name after its last `LOAD`, an object parameter called by `obj.method()` after a `LOAD` with tree/bytecode parity, stage2-vs-stage1 byte parity over two `CALL`/`CALL_METHOD` last-use cases, a store run abutting a loop header, and a loop above a nested helper, and exact line-and-message refusal parity for both malformed multiple-assignment forms. |
| tests/typed_catch_test.rs | +5/−4 | Phase-149's format-version snapshot moves from 6 to 7 with the addition of `DROP` at byte 50 (a snapshot of the version word, not a claim that no later instruction may bump it). |
| tests/bytecode_test.rs | +15/−2 | Instruction-sequence expectations gained the `DROP` the compiler now emits; the opcode table test now ends at `DROP` (byte 50); the unknown-opcode refusal test requires the format version in the error. |
| docs/BYTECODE.md | +19/−12 | Version 7: restores the two numbered format rules with rule 2 stating that an addition an earlier reader would refuse (an instruction at a previously unused byte included) bumps `FORMAT_VERSION`, removes the additive-instruction exception row, records version 7's `DROP` at byte 50 in the version table with the 3/4/6 precedent, and states the version-naming unknown-opcode refusal. |
| NATIVE.md | +16/−16 | Citations follow the shifted `format.rs` and `BYTECODE.md` lines; the `.rbc` version it names is 7, and the deferred work's "new opcodes, that is a new format version" wording is restored. |
| README.md | +1/−1 | Bytecode format named v7. |

### Resumed attempt
Round 2 kept `FORMAT_VERSION` at 6 and softened the format rule to allow an
instruction added at an unused byte to skip a bump. Review round 3 found that
rule contradicts the file's own history (versions 3, 4 and 6 each added
instructions at unassigned bytes and each bumped the word), leaves two byte
streams both claiming version 6 with only one readable by a version-6 build,
and contradicts the version-6 comment in `src/bytecode/format.rs` saying the
version was bumped with the addition. The word therefore moves to 7: `DROP` at
byte 50 is version 7, `docs/BYTECODE.md` restores the two numbered rules with
rule 2 stating that an addition an earlier reader would refuse bumps the
version, and the version table records version 7 with the 3/4/6 precedent.
`tests/typed_catch_test.rs:923` (phase-149's "the format version is unchanged")
is a snapshot of the version word, not a claim that no later instruction may
bump it; it now asserts 7. `bootstrap/compiler.rb`, `NATIVE.md` and `README.md`
emit and state 7. The resumed tree also removed the scratch benchmark probe
`tests/zz_tmp_bench.rs`, which was not phase work and made `cargo test` fail.

### Resumed attempt — cycle-collector wake-up race in the parallel suite
The gate's fast suites failed intermittently on
`interpreter::tests::edge_a_mid_run_collected_cycle_cannot_be_revived`, and the
same race could fail `edge_a_dropped_cycle_is_collected_mid_run_by_the_statement_cadence`
and the bytecode cadence test. The process-wide `CYCLE_CANDIDATES` flag was
cleared before the collection lock was held, and releases armed it before
dropping the value/scope that was the cycle's outside root, so a collector on
another test thread could consume the wake-up and scan while the released
handle still kept the cycle alive. `mark_cycle_candidate()` now promotes the
staged registry before storing the flag, `note_released_optional()` and the new
`note_released_scope()` drop the released handles before arming it,
`collect_then()` only peeks and clears the flag inside
`collect_cycles_locked()` under the collection lock, and the cycle tests share
one `cycle_test_lock()`, observe a weak strong count rather than taking a
transient strong handle with `upgrade()`, and keep driving trivial statements
until a concurrent pass finishes. `src/repl/mod.rs`'s test-only `script_editor`
now runs the script through `/bin/sh` so a parallel test's inherited writer
descriptor cannot cause `ETXTBSY`.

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
| edge_a_nested_helper_disables_an_earlier_loop_variable_drop | nesting / loop containment: a helper declared after a loop pushes the boundary past the back edge, so the loop variable's drop is skipped rather than emitted outside the loop where it would remove the shadowed binding; also pins stage-2 byte parity |
| edge_a_parameter_called_after_its_last_load_is_not_dropped | callee use / boundary: a function-valued parameter loaded once and then called by name through `CALL` keeps its local binding until after the call, with tree/bytecode parity |
| edge_an_object_parameter_method_call_after_a_load_is_not_dropped | dotted receiver use / boundary: an object parameter used through `CALL_METHOD` after a `LOAD` keeps its local binding through the method call, with tree/bytecode parity |
| edge_stage2_agrees_with_stage1_on_parameter_call_and_method_drop_branches | selfhost fixed point: stage 2 compiles the `CALL`-callee and dotted `CALL_METHOD`-receiver last-use cases to the same bytes stage 1 emits |
| edge_stage2_agrees_with_stage1_on_a_store_run_abutting_a_loop_header | selfhost fixed point: stage 2 compiles a multiple-assignment store run abutting a loop header and agrees byte-for-byte with stage 1 |
| edge_stage2_refuses_malformed_multiple_assignment | malformed input / failure path: both stages refuse an arity mismatch and a duplicated name, stage 2 at stage 1's line and with stage 1's wording |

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
| nesting_recursion | covered by `edge_nested_loops_drop_each_variable_before_its_own_back_edge` (nested loops), `edge_a_closure_capture_still_sees_a_dropped_loop_variable` (nested function inside a loop), `edge_a_nested_helper_disables_an_earlier_loop_variable_drop` (a nested helper after an earlier loop), and the nested-declaration barrier. |
| duplicate_missing_keys | N/A: bindings are name-indexed scopes, not records; a missing local is a no-op by design (a global of that name is left alone). The duplicate-name form of multiple assignment is covered by `edge_stage2_refuses_malformed_multiple_assignment`. |
| malformed_input | covered by the missing-constant `DROP` test (decoded operand that names nothing) and by both stage-2 refusal-parity cases in `edge_stage2_refuses_malformed_multiple_assignment`. |
| resource_limit | covered in effect: the drop releases the loop turn's value before the next turn, which is the point of the change; step budget and call-depth guards are untouched. |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 875 passed, 0 failed (100 consecutive parallel runs, 0 failed) |
| cargo test --test phase_156_drop_insertion_test | 21 passed, 0 failed |
| cargo test --test bytecode_test | 51 passed, 0 failed |
| cargo test --test bytecode_docs_test | 21 passed, 0 failed |
| cargo test --test typed_catch_test | 19 passed, 0 failed |
| cargo test --test disasm_cli_test | 11 passed, 0 failed |
| cargo test --test repl_test | 123 passed, 0 failed |
| cargo test --test bytecode_vm_test | 86 passed, 0 failed |
| cargo test --doc | 2 passed, 0 failed |
| cargo test (full suite) | deferred to the dispatcher gate after this fix round; not re-run locally |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-156" | pass |

## Invariants touched
- Bytecode instruction set gained `DROP` at byte 50, and `FORMAT_VERSION` moved 6 → 7 with the addition, as versions 3, 4 and 6 did; no byte value already written changed meaning. An unknown opcode refusal names the format version it read.
- No language syntax, `Value` variant, or `Error` variant changes. Both engines produce the same output and the same errors as before (differential parity tests pass), including parameters used as callees or dotted method receivers after a `LOAD`. The self-hosted compiler now parses and compiles the existing multiple-assignment syntax so its drop-insertion pass is testable against stage 1 on a real `STORE` run, and its two refusal diagnostics match stage 1's line and wording.

## Known gaps / follow-ups
- Drop insertion is conservative: `set`-bound locals are not dropped early because a name may resolve to a global at run time, and modules/object bodies own no bindings this pass may release. A parameter last read inside a loop that is not its own loop is skipped rather than moved past the loop, because a drop inside the loop would make the next turn read a stale outer binding; `edge_a_parameter_read_inside_a_loop_is_not_dropped_inside_it` pins that explicit no-drop. The block-wide barrier is also conservative: a nested declaration anywhere later in the block delays a drop until after the last one, so a function declaring a helper at its bottom leaves its parameters to frame teardown rather than dropping early, and a loop variable whose own last use is before a later declaration is skipped rather than released outside the loop where the binding would be the one the loop shadowed (`edge_a_nested_helper_disables_an_earlier_loop_variable_drop`). A slot-resolved compiler is where a complete liveness pass belongs; recorded here rather than smuggled into this phase.
- The cycle collector still uses a single process-wide candidate flag; cycle tests serialise with `cycle_test_lock()` and tolerate an unrelated concurrent test consuming the flag by continuing to drive statements until the collection is observable rather than switching to per-thread flags, which is a collector design change outside this phase. The earlier adaptive cycle-collection cadence change in `src/value.rs` and `src/interpreter.rs` remains removed; `DROP` and scope releases use `note_released_scope` / `note_released_optional`, and collection cadence remains at the base interval in both engines.
- `DROP` is a no-op for a name no local scope holds, so an over-eager future insertion cannot corrupt a global, but it also cannot be detected as a bug by output alone; the malformed-operand test is the only failure channel.
- A loop variable's last-use `DROP` sits before the back edge, so a `break` (or falling out of a sequence loop) that leaves before executing it does not run that instruction. The binding is still released on that path: `BytecodeVm::leave_loop` truncates the loop's iteration scope and restores any outer binding the loop body shadowed. Emitting an extra exit-boundary `DROP` would run *after* that restore and could remove the outer binding, so none is emitted; `edge_a_loop_variable_drops_on_the_break_path` pins the release and restoration on both engines.
