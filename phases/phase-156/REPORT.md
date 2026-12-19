# Phase 156 — Implement Scope-Based Deterministic Drop Insertion in Bytecode Compiler

## What changed
| File | Lines | What |
|---|---|---|
| src/bytecode/codegen.rs | +164 | `insert_drops()`: after a function/method parameter, a catch variable, or a loop-owned variable is read for the last time in its block, emit `DROP` at that boundary. Jump/`might fail` targets are rewritten through the insertion map; a drop never moves across a nested declaration or the end of a protected region, never splits a consecutive `STORE` run, and never leaves the loop it belongs to. |
| src/bytecode/opcode.rs | +13 | `Opcode::Drop` at byte 50, with name/operand metadata and a table entry. |
| src/bytecode/vm.rs | +21 | `Opcode::Drop` execution: `drop_binding` removes the innermost local binding with that name and notes the value for the cycle collector; a name only a global holds is left alone. |
| src/bytecode/format.rs | +6 | `FORMAT_VERSION` stays 6; the version comment records that `DROP` is an additive byte-50 instruction. |
| bootstrap/compiler.rb | +221 | The same drop-insertion pass in the self-hosted compiler, emitting the same byte 50 and the same version word (6) as the Rust compiler. |
| tests/phase_156_drop_insertion_test.rs | +330 | Phase tests: loop-variable drop position, early-return parameter drop, break/`skip` parity with the tree engine, closure capture after drop, malformed `DROP` operands (missing and non-text constants), protected try-region barrier, nested loops, catch-variable drop with try/catch parity. |
| tests/bytecode_test.rs | +10 | Instruction-sequence expectations gained the `DROP` the compiler now emits; the opcode table test now ends at `DROP` (byte 50). |
| docs/BYTECODE.md | +8 | Documents `DROP` at byte 50 and why the additive byte did not bump the version. |
| NATIVE.md | +4/−4 | Citations follow the shifted `format.rs` lines; the `.rbc` version it names is 6. |
| README.md | +1/−1 | Stated bytecode format version is 6. |

### Resumed attempt
The previous attempt bumped `FORMAT_VERSION` 6 → 7, which the pre-existing
`tests/typed_catch_test.rs:923` pins to 6 (`the format version is unchanged`,
added by phase-149). That assertion is an existing contract, not a claim this
phase may re-scope, so the version word stays 6 and `DROP` is documented as an
additive byte 50: no file written before it can contain one, and a build older
than this one reads the version as 6 and refuses the instruction as unknown.
`docs/BYTECODE.md`, `NATIVE.md`, `README.md` and `bootstrap/compiler.rb` were
returned to version 6 to match.

## Tests added
| Test | Edge class covered |
|---|---|
| edge_a_loop_variable_drops_after_its_last_use_before_the_turn_ends | loop boundary / last-use position before the back edge |
| edge_a_parameter_drops_before_an_early_return | early return control flow |
| edge_break_and_skip_keep_the_same_answer_on_both_engines | break/`skip` parity with the tree engine |
| edge_a_closure_capture_still_sees_a_dropped_loop_variable | closure capture / nesting |
| edge_a_drop_naming_a_missing_constant_is_a_clean_error | malformed input / failure path (asserts an error, not a panic) |
| edge_catch_variable_drops_after_last_use_and_try_catch_matches_tree | try/catch unwind path and catch binding drop |
| edge_a_drop_naming_a_non_text_constant_is_a_clean_error | type mismatch / failure path (a `DROP` operand that names a number constant is a `Runtime` error) |
| edge_a_drop_never_lands_inside_a_protected_try_region | boundary / try-catch barrier: drop is placed after `END_TRY_MARKER` |
| edge_nested_loops_drop_each_variable_before_its_own_back_edge | nesting: each loop's variable drops before its own back edge, parity with tree engine |

## Edge-case matrix
| Row | Covered / N/A + why |
|---|---|
| empty | N/A: the pass reasons about instruction positions, not values; an empty block has no candidate and `insert_drops` returns before touching it. |
| singleton | covered by the loop test (a one-element list still drops before the back edge) and by the parameter test. |
| boundary | covered: drop is placed at `last_use + 1`, never at 0, and a target equal to `code.len()` is mapped past the inserted drops. |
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
| cargo test --all-targets | 3761 passed, 0 failed |
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 840 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-156" | pass |

## Invariants touched
- Bytecode instruction set gained `DROP` at byte 50. `FORMAT_VERSION` is unchanged at 6; no byte value already written changed meaning.
- No language syntax, `Value` variant, or `Error` variant changes. The tree-walking engine is untouched, and the bytecode engine produces the same output and the same errors as before (differential parity tests pass).

## Known gaps / follow-ups
- Drop insertion is conservative: `set`-bound locals are not dropped early because a name may resolve to a global at run time, and modules/object bodies own no bindings this pass may release. A slot-resolved compiler is where a complete liveness pass belongs; recorded here rather than smuggled into this phase.
- `DROP` is a no-op for a name no local scope holds, so an over-eager future insertion cannot corrupt a global, but it also cannot be detected as a bug by output alone; the malformed-operand test is the only failure channel.
