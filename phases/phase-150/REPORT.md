# Phase 150 — Add Bytecode Peephole Optimizer & Constant Folding Passes

## Reproduction (before the change)

`rb compile` on a literal expression emitted the arithmetic as run-time
instructions. The smallest reproduction was:

```sh
printf 'say 2 + 3\n' > target/tmp/fold_repro.rb
cargo run --quiet --bin rb -- compile target/tmp/fold_repro.rb -o target/tmp/fold_repro.rbc
cargo run --quiet --bin rb -- dis target/tmp/fold_repro.rbc
```

The disassembly held `PUSH_CONST 2`, `PUSH_CONST 3`, `ADD`; the constant pool
had no `5`. An `if no then ... else ... end` also emitted the dead branch and a
`JUMP_IF_FALSE`, even though the condition was a literal.

## What changed

| File | Lines | What |
|---|---|---|
| src/bytecode/codegen.rs | +113 −22 | Added memoized `fold_numeric`/`numeric_constant`; a numeric literal expression is lowered to one `PUSH_CONST`; a literal `if yes`/`if no` compiles only the branch that runs. Division/remainder by zero and non-finite results stay run-time operations. |
| bootstrap/compiler.rb | +118 −6 | Mirrored both passes in the stage-2 compiler (`fold_num`, `fold_num_bin`, `fold_num_apply`, and literal-branch pruning) so stage1 == stage2 stays byte-exact. Division/remainder by zero is refused explicitly; overflow is rejected by the same number constructor the VM uses, inside the `try`, so no separate guard is needed. |
| tests/phase_150_opt_test.rs | +295 | New targeted suite: folding, chains, dead branches, zero divisors, negative/fractional remainders, depth, side-effecting conditions, overflow. |
| tests/bootstrap_selfhost_test.rs | +33 | Adds unfoldable-literal and literal-`if` corpus programs so stage 1 and stage 2 agree on division/remainder by zero, overflow, empty-branch pruning, negative/fractional `mod`, and a near-`MAX_NESTING_DEPTH` chain through the stage-2 folder. |
| tests/bytecode_test.rs | +19 −25 | Three existing expected instruction sequences updated to the folded forms they now deliberately emit (no assertion weakened). |

The peephole is the sequence `PUSH_CONST a; PUSH_CONST b; ADD` collapsing to one
`PUSH_CONST (a op b)`. No opcode or `.rbc` format change was made, so the
format version stays `6` and every existing file still decodes.

The Rust folder memoizes only nodes that *cannot* fold, not every node. A
left-deep chain with an unfoldable bottom (`1 / 0 + 1 + 1 …`) is therefore still
linear, while a fully literal expression is folded from its root in one walk and
emitted as one constant. The stage-2 folder keeps no memo — stage 2 is the
byte-parity reference, not a performance gate, and its expression records have
no stable address to key on — so the near-`MAX_NESTING_DEPTH` chain below pins
its worst case against stage 1's bytes.

## Performance

Measured back-to-back on the same machine, base `ae0fbdf` versus the current
tree, both release builds with the same `rustc 1.100.1`. Each side was warmed
once and the nine timed runs alternated order; the figures are per-side medians.
Full raw runs, hardware profile and reproduction are appended to
[`docs/PERFORMANCE_HISTORY.md`](../../docs/PERFORMANCE_HISTORY.md).

| Workload | Before | After | Speedup |
|---|---:|---:|---:|
| compile 20,000 literal-arithmetic statements | 49.024 ms | 43.613 ms | **$1.12\times$** |
| run a 300,000-iteration literal-arithmetic loop | 391.565 ms | 214.444 ms | **$1.83\times$** |

The run multiplier is the phase's real gain: the loop executes one folded
`PUSH_CONST` per iteration instead of the arithmetic opcodes. The compile
multiplier is smaller because parsing dominates, but the optimized side still
wins because it stops recursing into a literal subtree once its root folds.
Both binaries print `3949999.9999831016` for the loop, and a 2,000-statement
literal file is byte-identical between the Rust compiler and
`bootstrap/compiler.rb`.

## Tests added

| Test | Edge class covered |
|---|---|
| constant_expressions_fold_at_compile_time | happy path: `2 + 3` emits one constant and no `ADD`, and prints `5` |
| a_chain_of_literal_arithmetic_folds_to_one_value | nesting: an entire literal chain leaves no arithmetic opcode |
| folded_remainders_agree_with_the_vm_on_negative_and_fractional_operands | numeric boundary: folded `mod` matches a live, unfolded `MOD` for `-7`, `7 mod -3` and `-7.5` operands |
| a_long_left_deep_chain_whose_deepest_node_cannot_fold_compiles | resource / nesting: exactly `MAX_NESTING_DEPTH` additions compile, one more is refused |
| empty_literal_if_branches_are_pruned | boundary: `if yes then end` and the empty-kept-branch `if no` shapes leave no jump and drop the dead branch |
| unreachable_literal_if_branches_are_pruned | boundary: both `if yes` and `if no` remove the dead branch and leave no jump |
| edge_division_by_zero_is_left_for_the_runtime | failure / numeric boundary: `1 / 0` keeps `DIV` and fails with `Division by zero` |
| edge_zero_dividends_fold_while_a_zero_divisor_does_not | zero / numeric boundary: `0 - 0` folds; `0 / 0` and `1 mod 0` stay run-time failures |
| edge_side_effecting_conditions_are_not_pruned | side effects: `if f() then` keeps its `CALL` and `JUMP_IF_FALSE` |
| edge_overflowing_literal_arithmetic_stays_a_runtime_failure | numeric boundary: `1e308 * 10` is not folded and still fails at run time |

Edge-case matrix:

| Row | Status |
|---|---|
| empty | N/A — the change is arithmetic on literals; empty text/list/record expressions have no literal arithmetic to fold |
| singleton | covered by `constant_expressions_fold_at_compile_time` (one binary expression) |
| boundary | covered by `unreachable_literal_if_branches_are_pruned` and the zero-divisor test |
| out_of_bounds | N/A — no indexing or jump-target growth is introduced; pruning emits fewer instructions and no dangling jumps |
| type_mismatch | N/A — only numeric-literal pairs are folded, so no mixed-type operation is turned into a constant |
| numeric_boundary | covered by division/modulo by zero and overflowed/non-finite results |
| unicode | N/A — text arithmetic is intentionally not folded |
| nesting_recursion | covered by `a_chain_of_literal_arithmetic_folds_to_one_value` |
| duplicate_missing_keys | N/A — no record or constant-pool key path changes |
| malformed_input | N/A — the frontend rejects malformed source before codegen; the corpus-family self-host test still passes |
| resource_limit | N/A — folding emits fewer instructions and creates no new recursion or loop |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --all-targets | 3790 passed, 0 failed |
| cargo test --lib | 804 passed, 0 failed |
| cargo test --test phase_150_opt_test | 10 passed, 0 failed |
| cargo test --test bytecode_test | 51 passed, 0 failed |
| cargo test --test bytecode_vm_test | 86 passed, 0 failed |
| cargo test --test differential_test | 85 passed, 0 failed |
| cargo test --test bootstrap_selfhost_test | 50 passed, 0 failed (includes self-compilation fixed point) |
| cargo test --test bootstrap_ship_test | 16 passed, 0 failed |
| cargo test --test disasm_cli_test | 11 passed, 0 failed |
| cargo test --test bytecode_docs_test | 21 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-150` | see the verify output recorded by the pipeline |

## Invariants touched

- None. `.rbc` format version 6 is unchanged, no opcode was added or renumbered,
  and `bootstrap/compiler.rb` still produces byte-identical output to the Rust
  compiler (verified by `edge_the_self_hosted_compiler_compiles_itself_byte_identically`).

## Known gaps / follow-ups

- Only numeric literal arithmetic is folded. Text concatenation, boolean
  literals, comparisons and unary `not`/`neg` are left as runtime operations, so
  their exact tree-walker error/short-circuit behaviour is unchanged.
- No new super-instruction opcode (`ADD_VAR` etc.) was added. That would require
  a `.rbc` format bump, a VM/disassembler arm and a second stage-2 implementation
  for the fixed point; the phase's safe peephole is the literal-arithmetic
  collapse above.
- Division/remainder by zero and non-finite results are deliberately not folded:
  they remain run-time refusals, which the tests pin.
- The stage-2 folder does not memoize per node. That is an accepted, documented
  divergence from the Rust pass: stage 2 exists for byte parity, not compile
  speed, and its record-shaped expressions have no stable address to key on.
  `edge_deep_literal_chain` exercises the worst-case near-`MAX_NESTING_DEPTH`
  chain through stage 2 and asserts stage 1 == stage 2.
