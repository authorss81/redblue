# Phase 156 — Implement Scope-Based Deterministic Drop Insertion in Bytecode Compiler

## What changed
| File | Lines | What |
|---|---|---|
| src/bytecode/codegen.rs | +236 | `insert_drops()`: after a function/method parameter, a catch variable, or a loop-owned variable is read for the last time in its block, emit `DROP` at that boundary. The last-use scan includes name-indexed `CALL` operands and the receiver prefix of dotted `CALL_METHOD` operands, because both resolve against the local scope without a preceding `LOAD`; treating them as uses keeps a function-valued parameter alive through `f(...)` and an object parameter alive through `obj.method()`. Jump/`might fail` targets are rewritten through the insertion map; a target naming a drop boundary lands *on* the inserted drop so every path through the boundary releases the binding. A drop never moves across a nested declaration or the end of a protected region, never splits a consecutive `STORE` run, and never leaves the loop it belongs to; the containment check runs after the `STORE`-run extension so that extension cannot carry a drop across a loop boundary. A loop variable whose last use is inside its own loop is skipped when a later barrier pushes the boundary past the back edge, because past the back edge `leave_loop` has truncated the iteration scope and a `DROP` there would remove the outer binding the loop shadowed (pinned by `edge_a_nested_helper_disables_an_earlier_loop_variable_drop`); a last use that itself comes after the loop reads the post-loop binding and keeps its release. A parameter last read inside another loop is explicitly skipped (pinned by `edge_a_parameter_read_inside_a_loop_is_not_dropped_inside_it`). The block-wide barrier is conservatively kept as a documented degradation for blocks that declare a later nested helper. |
| src/bytecode/opcode.rs | +13 | `Opcode::Drop` appended after main's `Match`, `EndMatch` and `MatchFail` at byte **53**, with name/operand metadata and a table entry. Main's pattern-matching opcodes remain at bytes 50–52. |
| src/bytecode/vm.rs | +45/−17 | `Opcode::Drop` execution: `drop_binding` removes the innermost local binding with that name and notes the value for the cycle collector; a name only a global holds is left alone. Scope teardown and shadowed-binding removal now release through `note_released_scope` / `note_released_optional`; cycle tests share the collector test lock and observe weak counts instead of transient strong handles. |
| src/bytecode/format.rs | +12/−4 | `FORMAT_VERSION` moved from 7 to **8**; the version comment keeps version 7's `MATCH`/`END_MATCH`/`MATCH_FAIL` and constant tag `Pattern` entry and records that version 8 added `DROP` at byte 53. Unknown-opcode refusal now names the format version (`unknown opcode byte <n> in bytecode format version <v>`). |
| bootstrap/compiler.rb | +395/−7 | The same drop-insertion pass in the self-hosted compiler, emitting the same byte 53 and the same version word (8) as the Rust compiler while preserving main's newer compiler code. Its last-use scan treats `CALL` (29) and the receiver prefix of dotted `CALL_METHOD` (30) as references, matching stage 1; the loop-containment check runs after the `STORE`-run extension and skips a loop variable whose boundary escaped its loop exactly as `src/bytecode/codegen.rs` does; the parser and codegen also accept multiple assignment so the store-run selfhost parity case can be compiled by both stages, and both malformed forms report at the comma's or offending name's line with stage 1's wording. |
| src/value.rs | +76/−15 | Preserves main's per-thread `THREAD_CYCLE_CANDIDATE` mechanism while applying the wake-up-race fixes: `mark_cycle_candidate()` promotes the staged registry before setting the thread and process flags; `note_released_optional()` and `note_released_scope()` drop the released handles before arming; `collect_then()` peeks both the process-wide and this thread's mark through `has_cycle_candidate_mark()` while `collect_cycles_locked()` clears both under the collection lock. Tests share `cycle_test_lock()`. |
| src/interpreter.rs | +43/−7 | Scope teardown releases through `note_released_scope`; cycle tests take the shared lock and observe weak counts with bounded statement driving so a concurrent collector can finish. |
| src/repl/mod.rs | +6/−1 | Test-only `script_editor` runs the script through `/bin/sh` rather than exec'ing a file that another test thread may still have open for writing (`ETXTBSY`). |
| tests/phase_156_drop_insertion_test.rs | +1212 | Phase tests: loop-variable drop position, early-return parameter drop, break/`skip` parity with the tree engine, closure capture after drop (including `DROP` position relative to `DEF_FUNCTION` and `CALL`), malformed `DROP` operands (missing and non-text constants), protected try-region barrier, nested loops, catch-variable drop with try/catch parity, explicit conservative no-drop for a parameter read inside another loop, a nested helper that disables an earlier loop variable's drop, a parameter drop waiting for a consecutive `STORE` run (both a single `set` and a multiple assignment), a multiple assignment at the top of a loop body combined with the loop boundary, a break that precedes the last-use drop still releasing the loop variable, a branch targeting a boundary where a `DROP` is inserted landing on the drop, a `might fail` guard whose recovery is shifted by an inserted drop with an actually-throwing try body behind it, a function-valued parameter called by name after its last `LOAD`, an object parameter called by `obj.method()` after a `LOAD` with tree/bytecode parity, stage2-vs-stage1 byte parity over two `CALL`/`CALL_METHOD` last-use cases, a store run abutting a loop header, and a loop above a nested helper, and exact line-and-message refusal parity for both malformed multiple-assignment forms. |
| tests/typed_catch_test.rs | +5/−4 | The format-version snapshot advances from 7 to 8 with the addition of `DROP` at byte 53 (a snapshot of the version word, not a claim that no later instruction may bump it). |
| tests/bytecode_test.rs | +15/−2 | Instruction-sequence expectations gained the `DROP` the compiler now emits; the opcode table test pins main's `MATCH`/`END_MATCH`/`MATCH_FAIL` at 50/51/52 and now ends at `DROP` (byte 53); the unknown-opcode refusal test requires the format version in the error. |
| docs/BYTECODE.md | +21/−13 | Version 8: keeps version 7's pattern-matching row (`MATCH`, `END_MATCH`, `MATCH_FAIL` at bytes 50–52 and constant tag 4 `Pattern`), adds version 8's `DROP` at byte 53, updates the two format rules so any addition an earlier reader would refuse bumps `FORMAT_VERSION`, and states `unknown opcode byte <n> in bytecode format version <v>`. |
| NATIVE.md | +21/−19 | Citations follow the shifted `format.rs` and `BYTECODE.md` lines; the `.rbc` version it names is 8, matching the merged format. |
| README.md | +1/−1 | Bytecode format named v8. |

### Resumed merge resolution
The recovered phase-156 branch was merged with `main` (which had already added
pattern matching as version 7). Conflicted files were resolved by keeping both
intents: main's `MATCH`/`END_MATCH`/`MATCH_FAIL` bytes 50–52 and `Pattern`
constant tag stay untouched, and `DROP` is appended at byte 53 with
`FORMAT_VERSION = 8`. `bootstrap/compiler.rb` emits the same version word 8 and
byte 53. Main's per-thread cycle-candidate mark is combined with the recovered
release-ordering and collector-lock race fixes, preserving the
`edge_a_candidate_consumed_by_another_thread_still_arms_this_threads_pass`
behaviour (`collect_then` now peeks both marks before collecting under the
lock). The phase report's earlier version-7 / byte-50 figures were from the
pre-merge branch and are superseded by version 8 / byte 53.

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
| numeric_boundary | N/A: no arithmetic is added; loop counters and `0/0` behaviour are unchanged. |
| unicode | N/A: the pass uses constant indices, not text comparison; Unicode names behave as before because `drop_binding` looks up the same decoded constant the loader uses. |
| nesting_recursion | covered by `edge_nested_loops_drop_each_variable_before_its_own_back_edge` (nested loops), `edge_a_closure_capture_still_sees_a_dropped_loop_variable` (nested function inside a loop), `edge_a_nested_helper_disables_an_earlier_loop_variable_drop` (a nested helper after an earlier loop), and the nested-declaration barrier. |
| duplicate_missing_keys | N/A: bindings are name-indexed scopes, not records; a missing local is a no-op by design (a global of that name is left alone). The duplicate-name form of multiple assignment is covered by `edge_stage2_refuses_malformed_multiple_assignment`. |
| malformed_input | covered by the missing-constant `DROP` test (decoded operand that names nothing) and by both stage-2 refusal-parity cases in `edge_stage2_refuses_malformed_multiple_assignment`. |
| resource_limit | covered in effect: the drop releases the loop turn's value before the next turn, which is the point of the change; step budget and call-depth guards are untouched. |

## Gates
| Gate | Result |
|---|---|
| cargo test (all fast suites: `--lib --bins` plus every `tests/*.rs` target except the three heavy differential/selfhost/ship suites) | 4109 passed, 0 failed, 0 ignored (run with `TERM=xterm-256color`; the local shell sets `TERM=dumb`, which the pre-existing `repl_color_test` treats as forcing ASCII) |
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 886 passed, 0 failed |
| cargo test --test phase_156_drop_insertion_test | 21 passed, 0 failed |
| cargo test --test bytecode_test | 51 passed, 0 failed |
| cargo test --test bytecode_docs_test | 21 passed, 0 failed |
| cargo test --test typed_catch_test | 19 passed, 0 failed |
| cargo test --test when_matching_test | 13 passed, 0 failed |
| cargo test --test unreviewed_work_ack_test | 32 passed, 0 failed |
| cargo test --doc | 2 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-156" | pass |

## Invariants touched
- Bytecode instruction set gained `DROP` at byte 53, appended after main's existing `MATCH`/`END_MATCH`/`MATCH_FAIL` bytes 50–52, and `FORMAT_VERSION` moved 7 → 8 with the addition, as versions 3, 4, 6 and 7 did; no byte value already written changed meaning. An unknown-opcode refusal names the format version it read.
- Main's pattern matching (bytes 50–52, `Constant::Pattern`, parser/codegen/analyzer/VM support) is preserved unchanged; the merged compiler and self-hosted compiler both emit version 8 and `DROP` at byte 53.
- No language syntax, `Value` variant, or `Error` variant changes. Both engines produce the same output and the same errors as before (differential parity tests pass), including parameters used as callees or dotted method receivers after a `LOAD`. The self-hosted compiler now parses and compiles the existing multiple-assignment syntax so its drop-insertion pass is testable against stage 1 on a real `STORE` run, and its two refusal diagnostics match stage 1's line and wording.
- Cycle collection keeps main's per-thread candidate mark and the process-wide mark; releases drop their last handle before marking and collectors clear flags inside the lock.

## Known gaps / follow-ups
- Drop insertion is conservative: `set`-bound locals are not dropped early because a name may resolve to a global at run time, and modules/object bodies own no bindings this pass may release. A parameter last read inside a loop that is not its own loop is skipped rather than moved past the loop, because a drop inside the loop would make the next turn read a stale outer binding; `edge_a_parameter_read_inside_a_loop_is_not_dropped_inside_it` pins that explicit no-drop. The block-wide barrier is also conservative: a nested declaration anywhere later in the block delays a drop until after the last one, so a function declaring a helper at its bottom leaves its parameters to frame teardown rather than dropping early, and a loop variable whose own last use is before a later declaration is skipped rather than released outside the loop where the binding would be the one the loop shadowed (`edge_a_nested_helper_disables_an_earlier_loop_variable_drop`). A slot-resolved compiler is where a complete liveness pass belongs; recorded here rather than smuggled into this phase.
- `DROP` is a no-op for a name no local scope holds, so an over-eager future insertion cannot corrupt a global, but it also cannot be detected as a bug by output alone; the malformed-operand test is the only failure channel.
- A loop variable's last-use `DROP` sits before the back edge, so a `break` (or falling out of a sequence loop) that leaves before executing it does not run that instruction. The binding is still released on that path: `BytecodeVm::leave_loop` truncates the loop's iteration scope and restores any outer binding the loop body shadowed. Emitting an extra exit-boundary `DROP` would run *after* that restore and could remove the outer binding, so none is emitted; `edge_a_loop_variable_drops_on_the_break_path` pins the release and restoration on both engines.
- The local `TERM=dumb` environment makes the pre-existing `repl_color_test::the_banner_is_ascii_when_asked_and_unicode_otherwise` fail because it treats `TERM=dumb` as forcing ASCII; the fast suites were run with `TERM=xterm-256color`. That test was not changed by this phase.
