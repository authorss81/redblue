# Phase 192 — Native machine-code backend for verified SSA IR

## What changed
| File | Lines | What |
|---|---|---|
| src/bytecode/jit.rs | +2108 (new) | Native backend over phase-191 verified `IrFunction`: validates and prepares IR (constant/name/value/block checks; value, block, instruction caps before emission; incremental code-byte cap while emitting), emits x86-64 machine code into a W^X anonymous page via `mmap`/`mprotect` on Unix x86-64, binds runtime trampolines through a C ABI with instruction offsets mapping to source spans, provides inline tagged small-integer `ADD`/`SUB`/`MUL` fast paths with signed-overflow and `±2^53` range guards that fall back to shared `runtime::binary_op`, preserves full runtime error labels/messages/spans/display through trampolines, charges a loop-header step budget returning `Error::Limit` parity, refuses `ADD_INT`/`ADD_NUM` as unsupported rather than mis-mapping them to generic add, guards host-side nested entries with `NativeSession` depth checks, and runs the same verified IR through a portable reference evaluator on every other target or when selected explicitly |
| src/bytecode/mod.rs | +1 | Export `pub mod jit;` |
| tests/phase_192_native_jit_test.rs | +860 (new) | 16 differential/edge tests comparing native and portable backends against the bytecode VM and tree-walking interpreter, including integer overflow fallback, host-side depth trap, invalid/tampered IR, unsupported opcodes, full runtime error span/display parity, loop step-budget limit, platform backend selection, constant/drop parity, oversized IR, Unicode, empty/zero-iteration programs and initial bindings |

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
| edge_back_edge_step_budget_stops_runaway_loop | Resource limit: loop-header step budget stops a runaway `while` loop with `Error::Limit` label/message/span parity; finite loop stays within budget |
| edge_native_backend_unsupported_platform_contract | Backend selection contract on supported and unsupported targets; explicit native returns `UnsupportedPlatform` where unavailable |
| edge_constant_declaration_reassignment_and_drop_parity | Duplicate constant declaration, constant reassignment refusal, and `DropBinding` output parity against the bytecode VM |
| edge_oversized_ir_is_refused_before_emission | Failure asserted: instruction-count cap rejects oversized IR before machine-code emission |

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
| resource_limit | Covered for the implemented guards — loop-header step budget returns `Error::Limit` with label/message/span parity and bounds a runaway loop (`edge_back_edge_step_budget_stops_runaway_loop`); value/block/instruction caps are checked before emission and the code-byte cap is enforced incrementally during emission; `NativeSession` depth guard covers host-side nested entries only until native calls exist |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | pass (1001 library tests, 0 failed) |
| cargo test --test phase_192_native_jit_test | pass (16 tests, 0 failed) |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-192" | pass (preflight clean) |

## Invariants touched
- Language syntax/semantics unchanged; native execution returns the same returned values, `say` output, and full runtime error labels, messages, spans and display as the bytecode VM and tree-walking interpreter on the covered verified-IR subset.
- Native integer arithmetic never wraps: guards fall back to `runtime::binary_op` for overflow, non-integers and values outside the exactly representable `±2^53` range.
- Unsupported opcodes, malformed IR and platform mismatches fail cleanly without executing memory; native pages are mapped read/execute-only after code copy.
- Loop-header entries charge a native step budget that reports the same `Error::Limit` message/label and source span as the VMs, so a runaway loop in the supported subset terminates cleanly.
- `DropBinding` is a no-op for top-level globals in the supported main-only subset, matching the bytecode VM where `DROP` only releases local bindings.
- Call-depth limits from `NativeSession` are enforced on host-side guarded entries (`run_in_session`) and released on drop without leaking depth; generated native code cannot yet emit calls.

## Known gaps / follow-ups
- Direct native code emission is implemented for Unix x86-64 only; ARM64 and non-Unix targets use the portable evaluator by default or return `UnsupportedPlatform` when native is explicitly requested.
- The supported native opcode subset is the phase-191 core IR (constants, variables, arithmetic/comparisons, unary ops, `say`, branches, jumps and phis); calls, lists, records, pattern constants and iterator-loop setup remain cleanly unsupported. `ADD_INT`/`ADD_NUM` are also refused because codegen does not emit them, and mapping them to generic add would be unsound.
- Native loops charge a loop-header step budget, but they do not yet implement the VM's per-loop iteration cap, full statement-level step accounting, or OSR/deoptimization handoff; scoped locals/loop-variable stores and function calls remain outside the supported subset. The `NativeSession` depth guard therefore only covers host-side nested entry until native calls land.
