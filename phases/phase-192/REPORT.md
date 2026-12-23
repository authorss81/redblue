# Phase 192 — Native machine-code backend for verified SSA IR

## What changed
| File | Lines | What |
|---|---|---|
| src/bytecode/jit.rs | 2560 lines | Native backend over phase-191 verified `IrFunction`: validates and prepares IR (constant/name/value/block checks; value, block, instruction caps before emission; incremental code-byte cap while emitting), emits x86-64 machine code into a W^X anonymous page via `mmap`/`mprotect` on Unix x86-64, binds runtime trampolines through a C ABI with instruction offsets mapping to source spans (and a neutral unknown span when no source map exists), provides inline tagged small-integer `ADD`/`SUB`/`MUL` fast paths with signed-overflow and `±2^53` range guards that fall back to shared `runtime::binary_op`, preserves full runtime error labels/messages/spans/display through trampolines (including `JitError` Display delegating to the inner `Error`), charges the VM's statement-level step budget through statement markers and loop turns (and one step per lowered IR instruction when no source statement markers exist), enforces the VM's per-loop iteration cap with per-loop counters reset on every edge that leaves a loop's region (including `break` / `return`-like jumps, not only the condition edge) and loop sites derived from the chunk's `loop_sites` metadata when source is available (falling back to CFG natural-loop regions for source-less IR), accepts headers with any number of conditional back edges, reports boxed-value limit spans at the first instruction instead of an unknown span, and surfaces initial-environment boxing failures before execution, reports returned-value decode failures at the returning block's offset, bounds retained heap-boxed values with `MAX_NATIVE_BOXES` returning a clean `Error::Limit`, refuses `ADD_INT`/`ADD_NUM` as unsupported rather than mis-mapping them to generic add, guards host-side nested entries with `NativeSession` depth checks, and runs the same verified IR through a portable reference evaluator on every other target or when selected explicitly |
| src/bytecode/ir.rs | +75 | Lower `BREAK` / `SKIP` to verified `IrTerminator::Jump` CFG edges using the chunk's loop sites so the native backend can execute break/skip loops with VM parity |
| src/bytecode/mod.rs | +1 | Export `pub mod jit;` |
| tests/phase_192_native_jit_test.rs | 1853 lines | 28 differential/edge tests comparing native and portable backends against the bytecode VM and tree-walking interpreter with full returned-value equality, including integer overflow fallback, host-side depth trap, invalid/tampered IR, unsupported opcodes, full runtime error span/display parity, statement-level step-budget and per-loop iteration-cap parity under identical pinned limits (including the exact-cap/one-over boundary and nested loops re-entering an inner loop at the cap so counter resets are observable), boxed-value cap, source-less straight-line IR step charging, returned values without `say`, platform backend selection, constant/drop parity, oversized IR, Unicode, empty/zero-iteration programs, initial bindings, loop sites after a preceding statement, source-less repeat headers branching to two body blocks, and permuted block-table rejection |

## Tests added
| Test | Edge class covered |
|---|---|
| native_jit_matches_interpreter_and_bytecode_vm | Differential happy path: loops, branches, comparisons, `say`, fast-path counters |
| edge_integer_overflow_falls_back_to_runtime_without_wrapping | Numeric boundary: `±2^53`, multiplication overflow, negative values |
| edge_recursion_depth_trap_is_a_clean_runtime_error | Resource limit: host-side guarded call-depth entry trap, label/message, guard release |
| edge_invalid_ir_is_rejected_before_mapping_code | Failure asserted: out-of-range constant/value, malformed phi |
| edge_unsupported_opcode_is_reported_without_execution | Failure asserted: list construction and `CALL` refused cleanly; `ADD_INT`/`ADD_NUM` refused rather than using generic add |
| edge_runtime_errors_keep_message_and_label | Failure asserted: division by zero message/label parity |
| edge_empty_and_negative_loop_programs_agree | Empty program, zero values, negative loop arithmetic |
| edge_session_depth_guard_resets_after_successful_runs | State reset across repeated guarded host-side runs |
| edge_type_mismatch_and_missing_variable_errors_are_preserved | Type mismatch and unbound-variable runtime errors through both backends |
| edge_zero_loop_unicode_and_safe_integer_boundaries_agree | Zero-iteration loop, Unicode text, inclusive safe-integer boundaries |
| edge_initial_bindings_use_slot_names_not_sorted_names | Initial environment bindings and slot-name ordering |
| edge_runtime_error_spans_and_display_match_bytecode_vm | Runtime error span, line/column and full display parity with the bytecode VM through both backends |
| edge_back_edge_step_budget_stops_runaway_loop | Resource limit: loop-header step budget stops a runaway `while` loop with `Error::Limit` label/message/span parity under pinned identical limits; finite loop stays within budget |
| edge_native_backend_unsupported_platform_contract | Backend selection contract on supported and unsupported targets; explicit native returns `UnsupportedPlatform` where unavailable |
| edge_constant_declaration_reassignment_and_drop_parity | Duplicate constant declaration, constant reassignment refusal, and `DropBinding` output parity against the bytecode VM |
| edge_oversized_ir_is_refused_before_emission | Failure asserted: instruction-count cap rejects oversized IR before machine-code emission |
| edge_ir_only_straight_line_charges_step_budget | Failure asserted: source-less loopless IR compiled through `compile_function*` charges one step per lowered instruction and reports `Error::Limit` at `max_steps=1` |
| edge_returned_value_without_say_matches_bytecode_vm | Differential returned values (numbers and text) on programs whose last expression is returned rather than `say`'d |
| edge_loop_iteration_cap_matches_bytecode_vm | Resource limit: same pinned `max_iterations`/`max_steps` on both engines produces identical `Error::Limit` label/message/span/display for `while` and `repeat ... until` loops; a finite 5-turn loop succeeds while a 6th turn fails identically |
| edge_nested_loop_resets_counter_between_outer_entries | Resource limit / state reset: an outer loop re-enters an inner loop of exactly `max_iterations` turns four times for both `while` and `repeat ... until` inner loops; both backends finish successfully and match the bytecode VM's output and returned value, pinning per-loop counter resets on exit |
| edge_boxed_value_limit_is_enforced | Resource limit: unbounded non-integer arithmetic in a loop with pinned limits stops cleanly at `MAX_NATIVE_BOXES` with an `Error::Limit` runtime failure on both backends |
| edge_nested_loop_break_resets_inner_counter_between_outer_entries | Resource limit / state reset: nested `while` and `repeat ... until` inner loops that exit via `break` after two turns are re-entered four times under `max_iterations=4`; both backends finish successfully and match the bytecode VM's output and returned value, pinning reset on non-condition exits |
| edge_loop_without_back_edge_still_charges_turns_and_cap | Resource limit / metadata parity: a `while` loop whose body always `break`s has no back edge in the lowered CFG, yet still charges its turn at the bytecode VM's exact step-budget boundary (one step short fails identically; exact budget succeeds) |
| edge_repeat_header_with_multiple_conditional_back_edges_compiles | Failure asserted: a verified source-less IR `repeat`-style header with two conditional back edges into it compiles instead of `InvalidIr`, runs to n=5 on both backends, and enforces the per-loop cap at the exact boundary |
| edge_skip_in_loop_lowers_and_matches_bytecode_vm | Differential `SKIP` lowering: a loop skipping one turn lowers through verified IR and matches bytecode VM output and returned value on both backends |
| edge_loop_without_back_edge_after_statement_still_charges_turns_and_cap | Regression: a statement before a break-only `while`/`repeat` loop still lowers, runs with VM parity on both backends, and enforces the enclosing loop's turn cap |
| edge_sourceless_repeat_header_branching_to_two_body_blocks_charges_each_entry | Resource limit / loop kind: a source-less repeat CFG whose header branches to two body blocks charges every header entry, caps at 4 with the `'repeat'` label, and runs 5 turns successfully on both backends |
| edge_permuted_block_order_is_rejected_consistently | Failure asserted: an IR function with permuted block positions is rejected by `verify_function` and reported as `InvalidIr` by both backends |

### Mandatory edge-case matrix
| Class | Status |
|---|---|
| empty | Covered — `edge_empty_and_negative_loop_programs_agree` (empty source program, `Return(None)`), zero-iteration loop in `edge_zero_loop_unicode_and_safe_integer_boundaries_agree`, empty environment in other runs |
| singleton | Covered — single-block/single-value programs (`say 1`, `say 42`) in the trap and session tests |
| boundary | Covered — inclusive `MAX_SAFE_INT`/`MIN_SAFE_INT` arithmetic in `edge_zero_loop_unicode_and_safe_integer_boundaries_agree`; threshold/loop boundaries in the main differential test and step-budget finite loop |
| out_of_bounds | Covered — out-of-range constant index, SSA value id and malformed phi predecessor rejected before mapping code in `edge_invalid_ir_is_rejected_before_mapping_code`; oversized instruction stream rejected in `edge_oversized_ir_is_refused_before_emission`; unsupported opcodes in `edge_unsupported_opcode_is_reported_without_execution` |
| type_mismatch | Covered — `"x" - 1` falls through the runtime trampoline and preserves the bytecode VM's full label, message, span and display in `edge_type_mismatch_and_missing_variable_errors_are_preserved` and `edge_runtime_error_spans_and_display_match_bytecode_vm` |
| numeric_boundary | Covered — `±2^53`, overflow fallback, negative integers, multiplication overflow, division by zero |
| unicode | Covered — Unicode text constants and output in `edge_zero_loop_unicode_and_safe_integer_boundaries_agree` |
| nesting_recursion | Partial — the `NativeSession` depth guard and its release/reset are covered for host-side nested entry (`run_in_session`), but generated native code has no call opcode in this phase's supported IR, so native-to-native recursive calls cannot be entered yet; nested CFG loops/phis are covered, while nested lists/records/calls are rejected by the unsupported-opcode path |
| duplicate_missing_keys | Covered — missing variable through the trampoline in `edge_type_mismatch_and_missing_variable_errors_are_preserved`; duplicate constant declaration and constant reassignment in `edge_constant_declaration_reassignment_and_drop_parity`; record-key duplicates are N/A because records are not represented in the supported IR |
| malformed_input | Covered — tampered IR in `edge_invalid_ir_is_rejected_before_mapping_code`; unsupported opcode/bytecode (`CALL`, list construction, `ADD_INT`, `ADD_NUM`) in `edge_unsupported_opcode_is_reported_without_execution`; empty program in `edge_empty_and_negative_loop_programs_agree` |
| resource_limit | Covered for the implemented guards — statement-level step budget and per-loop iteration cap return `Error::Limit` with label/message/span parity under identical pinned limits and bound runaway loops (`edge_back_edge_step_budget_stops_runaway_loop`, `edge_loop_iteration_cap_matches_bytecode_vm`), while source-less IR charges one step per instruction (`edge_ir_only_straight_line_charges_step_budget`); retained boxed values are capped by `MAX_NATIVE_BOXES` with a clean `Error::Limit` (`edge_boxed_value_limit_is_enforced`); value/block/instruction caps are checked before emission and the code-byte cap is enforced incrementally during emission; `NativeSession` depth guard covers host-side nested entries only until native calls exist |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | pass (1001 library tests, 0 failed) |
| cargo test --test phase_192_native_jit_test | pass (28 tests, 0 failed) |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-192" | pass (preflight clean) |

## Invariants touched
- Language syntax/semantics unchanged; native execution returns the same returned values (compared for equality, not only kind), `say` output, and full runtime error labels, messages, spans and display as the bytecode VM and tree-walking interpreter on the covered verified-IR subset. `JitError`'s own `Display` delegates to the inner `Error` display for runtime failures and includes a location for traps when known.
- Native integer arithmetic never wraps: guards fall back to `runtime::binary_op` for overflow, non-integers and values outside the exactly representable `±2^53` range.
- Unsupported opcodes, malformed IR and platform mismatches fail cleanly without executing memory; native pages are mapped read/execute-only after code copy.
- Source statement markers charge the same one-step-per-statement budget as the bytecode VM, loop turns charge the VM's loop step after checking the per-loop iteration cap, and counters reset on every edge that crosses out of the loop's region (condition exit, `break`, or any other CFG exit) as well as when re-entering a header from outside. Loop sites come from the chunk's `loop_sites` metadata when source is present so loops whose back edge lowered away still charge turns and caps; source-less IR uses natural-loop CFG regions and accepts multiple conditional back edges. Both engines report the same `Error::Limit` message/label/span under identical `max_steps`/`max_iterations`, so a runaway loop terminates cleanly with VM parity.
- Returned-value decode failures report the span of the block that executed the `Return` rather than offset 0.
- Programs compiled from IR without a source statement map (`compile_function*`) charge one step per lowered IR instruction instead of silently skipping `max_steps`, so `.with_max_steps(n)` still bounds loopless IR.
- Heap-boxed runtime values are bounded by `MAX_NATIVE_BOXES` and exceeding the cap produces a clean `Error::Limit` runtime failure instead of unbounded allocation; constant-pool boxing and initial-environment boxing report at the first instruction's span and initial-environment failures return before any native/portable code runs.
- Programs compiled from IR without a source map (`compile_function*`) use a neutral unknown span rather than fabricating an IR offset as a source line.
- `DropBinding` is a no-op for top-level globals in the supported main-only subset, matching the bytecode VM where `DROP` only releases local bindings.
- Call-depth limits from `NativeSession` are enforced on host-side guarded entries (`run_in_session`) and released on drop without leaking depth; generated native code cannot yet emit calls.

## Known gaps / follow-ups
- Direct native code emission is implemented for Unix x86-64 only; ARM64 and non-Unix targets use the portable evaluator by default or return `UnsupportedPlatform` when native is explicitly requested.
- The supported native opcode subset is the phase-191 core IR plus lowered `BREAK` / `SKIP` control flow (constants, variables, arithmetic/comparisons, unary ops, `say`, branches, jumps, break/skip and phis); calls, lists, records, pattern constants and iterator-loop setup remain cleanly unsupported. `ADD_INT`/`ADD_NUM` are also refused because codegen does not emit them, and mapping them to generic add would be unsound.
- Native loops now share the VM's statement-level step budget and per-loop iteration cap, but they do not yet implement OSR/deoptimization handoff; scoped locals/loop-variable stores and function calls remain outside the supported subset. The `NativeSession` depth guard therefore only covers host-side nested entry until native calls land.
