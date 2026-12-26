# Phase 209 — Expand SSA IR & Native JIT Backend (Full Loops, Unboxed Floats, Calls/Inlining)

## What changed
| File | Lines | What |
|---|---|---|
| src/bytecode/ir.rs | +92 −7 | Call-aware lowering retains `CALL` as `IrOp::Call` and `DEF_FUNCTION` declarations (with template metadata and `Copy`) for the JIT inlining pass while the default lowering still rejects unsupported opcodes |
| src/bytecode/jit.rs | +1771 −88 | Direct-call inliner with callee source-span offsets, declaration pruning before IR verification, and refusal when a dropped callee parameter is later loaded; explicit public-API rejection of uninlined `IrOp::Call` with inlining guidance; lazily grown unboxed float tables sized from float constants plus a modest reserve; liveness-based float-slot recycling gated on an empty free stack and a dynamic-slot watermark; unboxed `f64` slots (`TAG_FLOAT`) with SSE2 arithmetic and exact safe-integer results; unboxed booleans (`TAG_BOOL`) so long loop conditions do not exhaust the monotonic box budget; call-aware `compile_block` so OSR inlines direct-call loops; native module and `ExecutableMemory` compiled strictly on Unix x86-64, with the mapped executable page released on drop |
| tests/phase_209_jit_expansion_test.rs | +1327 −0 | 30 integration tests for float loops, mixed numeric loops, zero-/two-arg/parameter-return/unary direct-call inlining, declaration-dominance and arity refusals for forward, conditional, or mismatched calls, unused declaration pruning, negative-zero preservation, inlined callee error spans, OSR float/direct-call completion, long int/float/call-loop slot-budget safety, non-finite float failures, refusal of impure/branching/value-observed callees, and public `compile_function*` rejection of retained `IrOp::Call` |
| tests/phase_192_native_jit_test.rs | +5 −3 | Re-pins the boxed-value limit test to fresh text boxes now that floats use recycled unboxed slots |
| docs/PERFORMANCE_HISTORY.md | +76 | Phase 209 cumulative table row and detailed same-machine measurements, including `scripts/bench_vs_rust.py` results and JIT-vs-portable/vs-bytecode timings |

## Tests added
| Test | Edge class covered |
|---|---|
| float_loop_uses_unboxed_f64_fast_path_on_both_backends | happy path + unboxed f64 path on native and portable backends |
| mixed_int_float_loop_matches_bytecode_and_hits_float_path | type coercion boundary: mixed int/float arithmetic |
| direct_call_loop_inlines_and_matches_bytecode | direct-call monomorphic inlining parity |
| edge_float_loop_non_finite_arithmetic_reports_runtime_error | failure assertion: non-finite float produces RuntimeError with matching span |
| edge_impure_callee_is_refused_before_native_emission | failure assertion: impure callee with side effect refused before emission |
| edge_osr_float_loop_completes_without_bailout | OSR entry/completion on hot float loop |
| edge_direct_call_value_observation_is_refused | failure assertion: function value observed as a value refused |
| edge_multi_block_callee_is_refused_for_inlining | failure assertion: branching/multi-block callee refused |
| edge_negative_fractional_float_loop_matches_bytecode | negative fractional boundary in unboxed f64 loop |
| edge_zero_iteration_float_loop_has_no_float_fast_path_hits | empty/zero-iteration loop boundary |
| edge_float_loop_integer_results_match_bytecode | exact integer result encoding from float arithmetic loop |
| edge_long_int_loop_exceeds_native_box_budget_without_exhausting_it | resource limit: 70,000-iteration int loop exceeds 65,536 box budget only because booleans remain unboxed |
| edge_long_inlined_call_loop_exceeds_native_box_budget_without_exhausting_it | resource limit: 70,000-iteration inlined direct-call loop over box budget |
| edge_long_float_loop_exceeds_native_box_budget_without_exhausting_it | resource limit: 70,000-iteration float loop recycles float slots and matches bytecode |
| edge_loop_header_roots_preheader_ssa_float_across_recycling | liveness root: pre-loop SSA float survives loop-header recycling while the body allocates recycled floats |
| edge_loop_header_roots_phi_float_result_across_recycling | liveness root: float phi result survives loop-header recycling while the body allocates recycled floats |
| edge_float_slot_limit_reports_float_limit_not_box_limit | failure assertion: genuinely exhausted float-slot table reports the float-slot limit message, not the boxed-value limit |
| edge_inlined_callee_runtime_error_reports_callee_span | failure assertion: error inside inlined callee reports callee body span, not call site |
| edge_direct_call_two_args_multi_instruction_callee | two-argument callee with multiple sequential SSA instructions and argument order |
| edge_direct_call_zero_arg_callee_matches_bytecode | zero-argument callee inlining parity |
| edge_public_compile_function_rejects_uninlined_call | failure assertion: verified hand-built IR containing retained `IrOp::Call` is rejected by both public `compile_function` entry points with inlining guidance |
| edge_osr_direct_call_loop_inlines_and_completes_natively | OSR + direct-call inlining completion without bailout |
| edge_float_loop_negative_zero_preserves_sign | numeric boundary: `-0.0` sign bit survives inline safe-integer encoding |
| edge_direct_call_parameter_return_inlines_copy | inlined callee returning a parameter directly (`IrOp::Copy`) parity |
| edge_direct_call_unary_callee_inlines_neg_and_not | inlined callee containing `IrOp::Unary` negation and logical not |
| edge_forward_direct_call_is_refused_before_declaration | failure assertion: call before its function declaration is refused, not inlined |
| edge_call_not_dominated_by_conditional_declaration_is_refused | failure assertion: call not dominated by a conditional declaration is refused |
| edge_direct_call_arity_mismatch_is_refused | failure assertion: direct call with wrong argument count is refused with expected arity |
| edge_unused_direct_function_declaration_is_pruned_safely | unused function declaration pruned without changing runtime result |
| edge_direct_call_mixed_float_callee_matches_bytecode | direct-call inlining with mixed int/float arithmetic and loop accumulation matches bytecode |
| edge_inlined_callee_dropped_parameter_reload_is_refused | failure assertion: a callee whose parameter is dropped and then loaded refuses inlining |

## Edge-case matrix coverage
- empty: covered by `edge_zero_iteration_float_loop_has_no_float_fast_path_hits` (loop body executes zero times).
- singleton and boundary: covered by the OSR threshold and exact-integer-result tests.
- out of bounds: N/A for this change; lowering bounds checks remain unchanged (covered by existing phase-192/193 tests).
- type mismatch: covered by `mixed_int_float_loop_matches_bytecode_and_hits_float_path`, `edge_inlined_callee_runtime_error_reports_callee_span`, and refusal tests.
- type coercion / numeric boundary: covered by `edge_negative_fractional_float_loop_matches_bytecode`, `edge_float_loop_integer_results_match_bytecode`, `edge_float_loop_negative_zero_preserves_sign`, and `edge_float_loop_non_finite_arithmetic_reports_runtime_error`.
- unicode and escapes: N/A; no text transformation changed (existing phase-192/193 tests still pass).
- nesting and recursion: N/A for new inlining scope; recursive/branching callees are refused by the multi-block guard; zero-arg and two-arg multi-instruction callees are covered by `edge_direct_call_zero_arg_callee_matches_bytecode` and `edge_direct_call_two_args_multi_instruction_callee`.
- duplicate and missing keys: N/A; no record/property behavior changed.
- malformed input: N/A; lexer/parser untouched.
- resource and state: covered by all three `edge_long_*_exceeds_native_box_budget_without_exhausting_it` tests (int, float, inlined call), `edge_loop_header_roots_preheader_ssa_float_across_recycling`, `edge_loop_header_roots_phi_float_result_across_recycling`, `edge_float_slot_limit_reports_float_limit_not_box_limit`, and OSR completion tests.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1016 passed, 0 failed |
| cargo test --test phase_209_jit_expansion_test | 30 passed, 0 failed |
| cargo test --test phase_192_native_jit_test | 28 passed, 0 failed |
| cargo test --test phase_193_osr_deopt_test | 20 passed, 0 failed |
| cargo test --test bytecode_test | 53 passed, 0 failed |
| cargo test --test bytecode_vm_test | 86 passed, 0 failed |
| cargo test --test phase_191_hot_loop_ir_test | 31 passed, 0 failed |
| cargo test --doc | 2 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-209" | manifest, report, diff hygiene, test policy pass; build/test gates skipped under preflight (report-honesty preflight warns under-claim against a stale 4877-test `/tmp/test.log` from a prior full run; the full gate runs cargo test) |

## Invariants touched
- Native and portable backends now execute unboxed `f64` arithmetic with `TAG_FLOAT` and exact integer re-encoding, and unboxed booleans with `TAG_BOOL`; float tables are allocated lazily from the float constant prefix plus a modest reserve and grow on demand, while loop headers recycle float slots from a liveness root set only after the free stack empties and the dynamic-slot watermark is crossed, so long int, float, and inlined-call loops above 65,536 iterations complete without boxed-value or float-slot limit failures and integer-only programs do not allocate float tables.
- Direct calls to pure single-block functions are inlined before verification/native emission for both full-chunk compilation and OSR block compilation only when the call is dominated by the runtime `DEF_FUNCTION` + `STORE` declaration; impure, branching, value-observed, arity-mismatched, forward, and conditionally declared callees are refused cleanly. Inlined parameter returns lower through `IrOp::Copy` and callee unary ops lower through `IrOp::Unary`; inlined instructions retain callee source spans (synthetic offsets mapped back to the call offset for OSR deopt), so runtime errors report the callee body line. Public `compile_function` / `compile_function_with_backend` reject a verified hand-built IR function that still contains `IrOp::Call` with `UnsupportedOperation("lower through compile_block/compile_chunk for call inlining")`.
- `BackendKind::native_supported()` and the native module (`native::compile`, `native::execute`, and `ExecutableMemory`) are compiled strictly on Unix x86-64 with SysV ABI + `mmap`/`mprotect`/`munmap`; non-Unix targets use the portable IR evaluator and explicit `X86_64Native` requests return `UnsupportedPlatform`.
- Runtime error labels, messages, spans, output buffering, step/loop caps, and OSR deoptimization snapshots remain shared with the bytecode VM. `edge_boxed_value_limit_is_enforced` now drives the heap-box cap with fresh text boxes instead of recycled float slots while keeping the exact boxed-value limit assertion.

## Known gaps / follow-ups
- Inlining intentionally covers only pure single-block callees; branching/recursive and multi-block callees are refused and remain on the VM fallback path. Multi-block callee inlining is a future optimization phase.
- The native emitter is Unix x86-64 only (SysV ABI), with no dormant Windows emitter source; Windows builds use the portable backend and explicit `X86_64Native` requests return `UnsupportedPlatform`.
- `rb run` CLI still uses the tree-walking interpreter unless OSR/JIT is invoked through the bytecode/native library API and VM settings; full CLI automatic JIT tiering remains a later phase.
