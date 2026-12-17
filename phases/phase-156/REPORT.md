# Phase 156 — Implement Scope-Based Deterministic Drop Insertion in Bytecode Compiler

## What changed
| File | Lines | What |
|---|---|---|
| src/bytecode/codegen.rs | +168 | Added `insert_drops()` pass: inserts `DROP` after last use for function/method params, catch vars, and loop-owned vars; rewrites jump targets and avoids splitting multi-store runs / unsafe loop drops. |
| src/bytecode/opcode.rs | +13 | Added `Opcode::Drop` (byte 50), name/arg metadata, and table entry. |
| src/bytecode/vm.rs | +21 | VM executes `DROP` by removing innermost local binding and noting released value. |
| src/bytecode/format.rs | +8 | Bumped format version to 7 with version comment for DROP. |
| docs/BYTECODE.md | +8 | Documented version 7 and DROP instruction. |
| bootstrap/compiler.rb | +221 | Mirrored drop-insertion pass in self-hosted compiler and bumped emitted format version to 7. |
| tests/phase_156_drop_insertion_test.rs | +199 | New phase tests for loop/early-return/break-skip/closure capture and malformed DROP error. |
| tests/bytecode_test.rs | +10 | Updated opcode/format expectations for DROP. |
| NATIVE.md | +20/-20 | Updated format-version references from 6 to 7 (factual). |
| README.md | +1/-1 | Updated stated bytecode format version to v7 (factual). |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_a_loop_variable_drops_after_its_last_use_before_the_turn_ends | loop boundary / resource release timing |
| edge_a_parameter_drops_before_an_early_return | early return control flow |
| edge_break_and_skip_keep_the_same_answer_on_both_engines | break/continue (skip) parity with tree engine |
| edge_a_closure_capture_still_sees_a_dropped_loop_variable | closure capture / nesting |
| edge_a_drop_naming_a_missing_constant_is_a_clean_error | malformed input / failure path |
| edge_catch_variable_drops_after_last_use_and_try_catch_matches_tree | try/catch unwind path parity and catch binding drop |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --test phase_156_drop_insertion_test | pass (6 passed, 0 failed) |
| cargo test --test bytecode_test | pass (51 passed, 0 failed) |
| cargo test --lib | 839 passed, 1 failed (unrelated intermittent `interpreter::tests::edge_a_mid_run_collected_cycle_cannot_be_revived` "did not panic as expected"; rerun alone passes) |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-156" | not run (verify.sh not present in this checkout) |

## Invariants touched
- Bytecode format version bumped 6 -> 7 to add `DROP` (opcode 50); decoder/version docs updated accordingly.
- No language syntax/Value/Error surface changes.

## Known gaps / follow-ups
- Drop insertion is conservative (params/catch vars/loop-owned vars only); `set`-bound locals are not dropped early because they may resolve non-locally by language rules.
- Full `cargo test --all-targets` and full gate were not rerun locally per instruction; dispatcher runs full verify gate.
