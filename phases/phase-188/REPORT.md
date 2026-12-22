# Phase 188 — Bytecode Type Specialization & Guarded Numeric Fast Paths

## Scope
The phase goal is "Add type-specialized VM opcodes (`ADD_INT`/`ADD_NUM` fast
paths with overflow/type guards) triggered on monomorphic loops". This phase
lands that runtime specialization inside the bytecode VM. It is **not**
whole-program static type inference, compiler-side lowering, or an unboxed
value representation: `src/bytecode/codegen.rs` still emits generic `ADD`,
operands remain boxed `Value`s, and the specialized opcodes are selected by
observed loop feedback and guard every execution before using the `i64` or
finite-`f64` path. Static lowering and unboxing remain future work, recorded
under Known gaps.

## What changed
| File | Lines | What |
|---|---|---|
| `src/bytecode/opcode.rs` | +19 −0 | Added `ADD_INT` (byte 54) and `ADD_NUM` (byte 55), with names and operand metadata; both pop two operands from the stack and carry no operand bytes. |
| `src/bytecode/vm.rs` | +308 −2 | Added per-site, per-block numeric feedback for `ADD` sites inside loops, keyed by chunk address plus block path and stored sparsely (only touched instruction offsets), so frames of the same block — repeated calls and nested catch bodies alike — share what the loop learned. The loop test uses `loop_written_at` so a block frame's enclosing `loop_owner` counts as being in a loop. After 8 consecutive observations of one numeric kind, an `ADD` site runs the guarded `ADD_INT` (exact-`i64`) or `ADD_NUM` (finite-`f64`) fast path; a type switch, non-finite sum, or `i64` overflow falls back to `runtime::binary_op(Add)` and resets the site to learn again. `ADD_INT`/`ADD_NUM` decoded directly from a `.rbc` are also guarded and fall back to generic `ADD`. Added `numeric_fast_path_hits()` / `numeric_fast_path_fallbacks()` counters. |
| `src/bytecode/format.rs` | +6 −1 | Bumped `FORMAT_VERSION` 8 → 9 and documented version 9's two opcodes. |
| `bootstrap/compiler.rb` | +1 −1 | The self-hosted compiler now writes format version word 9, keeping the stage1/stage2 fixed point byte-identical. |
| `tests/phase_188_numeric_specialization_test.rs` | +460 | 16 new phase tests covering specialization, mid-loop type switches, overflow, negative zero and >2^53 precision, non-finite sums, direct opcode guards, malformed stack, step budget, nested loops, an `if` inside a loop, a `catch` block inside a loop, and repeated function calls sharing feedback. |
| `tests/bytecode_docs_test.rs` | +74 −2 | Extended the doc guard to reject a stale `This build reads and writes \`N\`` sentence, and added the stale-copy rejection test. |
| `tests/bytecode_test.rs` | +20 −1 | Pinned `ADD_INT` at byte 54 and `ADD_NUM` at byte 55, the opcode table ending at `ADD_NUM`, and their no-operand metadata. |
| `tests/typed_catch_test.rs` | +5 −5 | Advanced the format-version snapshot from 8 to 9 and explained the new opcodes. |
| `docs/BYTECODE.md` | +10 −7 | Documented format version 9 everywhere including the normative `reads and writes` sentence, the version lists, the two opcode rows, the version-history entry, and the v9 disassembly banner. |
| `NATIVE.md` | +23 −22 | Updated the documented `.rbc` version to 9 and followed the shifted `format.rs`, `opcode.rs`, and `vm.rs` citations. |
| `README.md` | +1 −1 | Bytecode format named v9. |

## Tests added
| Test | Edge class covered |
|---|---|
| `hot_numeric_loop_uses_the_specialized_add_fast_path` | happy path: monomorphic integer loop specializes and returns the exact sum |
| `edge_mid_loop_type_switch_from_int_to_float_falls_back_safely` | mid-loop dynamic type switch from integer to float trips the `ADD_INT` guard and preserves the exact result |
| `edge_mid_loop_type_switch_from_int_to_text_falls_back_safely` | mid-loop dynamic type switch from numbers to text falls back to generic `ADD` and preserves string concatenation |
| `edge_integer_overflow_past_i64_falls_back_without_a_wrong_answer` | numeric boundary: crossing `i64::MAX` falls back to the generic `f64` path and matches the tree-walking VM |
| `edge_negative_zero_and_precision_boundary_add` | numeric boundary: a 12-turn `-0.0` loop keeps the negative sign bit, and a 10-turn loop from `4503599627370497` keeps the exact `f64` result past `2^53` while taking the specialized path |
| `edge_non_finite_float_sum_falls_back_to_the_generic_error` | numeric boundary / failure: a sum past `f64::MAX` falls back and keeps the exact `RuntimeError` |
| `edge_singleton_and_empty_loops_stay_generic_and_correct` | empty / singleton / boundary: 0, 1, and 8 turns stay generic; the 9th turn is the first specialized execution |
| `edge_nested_numeric_loops_specialize_without_drifting` | nesting: nested loops specialize without changing the result |
| `edge_add_inside_an_if_in_a_numeric_loop_specializes` | nesting / control flow: an `ADD` inside an `if` branch within a numeric loop specializes |
| `edge_add_in_a_catch_block_inside_a_loop_specializes` | nested block frame: a `catch` block pushed on every turn uses its enclosing `loop_owner` and shared block feedback, so its `ADD` specializes |
| `edge_repeated_function_calls_share_loop_specialization_feedback` | repetition / recursion: a second call to a loop-containing function reuses the block's learned specialization instead of retraining |
| `edge_add_int_and_add_num_round_trip_and_use_fast_paths` | round-trip: hand-built `ADD_INT`/`ADD_NUM` decode, disassemble, run, and report fast-path hits |
| `edge_add_int_falls_back_on_unicode_text_and_type_mismatch` | Unicode / type mismatch: specialized opcodes fall back on multi-byte text concatenation |
| `edge_add_num_on_mixed_types_preserves_the_runtime_error` | malformed input / failure: mixed text and number still produces `Cannot add non-numbers` |
| `edge_specialized_opcode_with_empty_stack_is_a_clean_error` | out of bounds / failure: a specialized opcode with no operands is a clean `Runtime` error, not a panic |
| `edge_specialized_fast_path_still_charges_the_step_budget` | resource limit: the step budget stops the loop even after specialization |

## Edge-case matrix
| Row | Covered / N/A + why |
|---|---|
| empty | covered by `edge_singleton_and_empty_loops_stay_generic_and_correct` (0 turns) and `edge_specialized_opcode_with_empty_stack_is_a_clean_error` (empty operand stack). |
| singleton | covered by `edge_singleton_and_empty_loops_stay_generic_and_correct` (1 turn and the 9th-turn threshold boundary). |
| boundary | covered by the threshold test (8 vs 9 turns) and `edge_integer_overflow_past_i64_falls_back_without_a_wrong_answer` (`i64` overflow boundary). |
| out_of_bounds | covered by `edge_specialized_opcode_with_empty_stack_is_a_clean_error`: popping from an empty stack is a `Runtime` error, not an index panic. |
| type_mismatch | covered by `edge_mid_loop_type_switch_from_int_to_float_falls_back_safely`, `edge_mid_loop_type_switch_from_int_to_text_falls_back_safely`, `edge_add_int_falls_back_on_unicode_text_and_type_mismatch`, and `edge_add_num_on_mixed_types_preserves_the_runtime_error`. |
| numeric_boundary | covered by `edge_negative_zero_and_precision_boundary_add` (`-0.0` keeps its sign bit and values past `2^53` match the tree-walking VM through the fast path), `edge_integer_overflow_past_i64_falls_back_without_a_wrong_answer` (crossing `i64::MAX`), and `edge_non_finite_float_sum_falls_back_to_the_generic_error` (past `f64::MAX`); `-0.0` and values beyond `i64` are guarded out of `ADD_INT` by `exact_i64`. |
| unicode | covered by `edge_add_int_falls_back_on_unicode_text_and_type_mismatch` (multi-byte text fallback). |
| nesting_recursion | covered by `edge_nested_numeric_loops_specialize_without_drifting`, `edge_add_inside_an_if_in_a_numeric_loop_specializes`, `edge_add_in_a_catch_block_inside_a_loop_specializes`, and `edge_repeated_function_calls_share_loop_specialization_feedback`. |
| duplicate_missing_keys | N/A: arithmetic operands are values, not records or maps; no keyed access is added. |
| malformed_input | covered by `edge_specialized_opcode_with_empty_stack_is_a_clean_error` and `edge_add_num_on_mixed_types_preserves_the_runtime_error`. |
| resource_limit | covered by `edge_specialized_fast_path_still_charges_the_step_budget`. |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 994 passed, 0 failed, 0 ignored |
| cargo test --test phase_188_numeric_specialization_test | 16 passed, 0 failed, 0 ignored |
| cargo test --test bytecode_test | 53 passed, 0 failed, 0 ignored |
| cargo test --test bytecode_docs_test | 22 passed, 0 failed, 0 ignored |
| cargo test --test typed_catch_test | 19 passed, 0 failed, 0 ignored |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-188" | pass (PREFLIGHT CLEAN; diff-based checks only) |

## Invariants touched
- Bytecode instruction set gained `ADD_INT` (byte 54) and `ADD_NUM` (byte 55); `FORMAT_VERSION` moved 8 → 9. No previously assigned byte value changed meaning, and the self-hosted compiler writes the matching version word 9.
- Language syntax, `Value` variants, and `Error` variants are unchanged. The fast paths preserve generic `ADD` results and error wording by falling back on non-integer/non-number operands, `i64` overflow, and non-finite sums.
- `ADD` outside a loop remains on the generic path; specialization state is per code block (shared across frames of that block) and per instruction site, and direct `ADD_INT`/`ADD_NUM` instructions guard every execution. A block-key hash collision could only make two blocks share counters; every fast path still guards its own operands, so answers and failures cannot change.

## Known gaps / follow-ups
- Specialization is runtime-only feedback inside the bytecode VM; the compiler still emits generic `ADD` and operands remain boxed `Value`s. No whole-program type inference, compiler lowering, or unboxed representation is part of this phase. A future phase can lower observed loop sites to `ADD_INT`/`ADD_NUM` in the instruction stream and extend the same guarded fast paths to `SUB`, `MUL`, and comparisons.
