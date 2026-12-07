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
| bootstrap/compiler.rb | +150 −10 | Mirrored both passes in the stage-2 compiler (`fold_num`, `fold_num_bin`, `fold_num_apply`, and literal-branch pruning) so stage1 == stage2 stays byte-exact. Division/remainder by zero is refused explicitly; overflow is rejected by the same number constructor the VM uses, inside the `try`, so no separate guard is needed. `fold_num` returns the fold result of each side, and `compile_expr` reuses it, so a line is walked once. |
| tests/phase_150_opt_test.rs | +295 | New targeted suite: folding, chains, dead branches, zero divisors, negative/fractional remainders, depth, side-effecting conditions, overflow. |
| tests/bootstrap_selfhost_test.rs | +100 | Adds unfoldable-literal and literal-`if` corpus programs so stage 1 and stage 2 agree on division/remainder by zero, overflow, empty-branch pruning, negative/fractional `mod`, and a near-`MAX_NESTING_DEPTH` chain through the stage-2 folder, plus a fold-count test that pins the stage-2 walk as linear. |
| tests/bytecode_test.rs | +19 −25 | Three existing expected instruction sequences updated to the folded forms they now deliberately emit (no assertion weakened). |
| tests/phase_150_opt_test.rs | +84 | Resumed-attempt edge tests: a nested parenthesised literal tree, text concatenation left run-time, a non-foldable faulting condition, and a comparison condition that must keep its jump. |
| src/bytecode/format.rs | +1 −1 | The new phase-150 row in `docs/PERFORMANCE_HISTORY.md` shifted the Cranelift citation from line 29 to line 30; the study-citation test was updated with it. |
| NATIVE.md | +1 −1 | The same citation (`docs/PERFORMANCE_HISTORY.md:29` → `:30`) in the prose so the study and the test agree. |
| tests/stdlib_module_names_test.rs, tests/wasm_test.rs | +10 −6 | Rustfmt-only reflow of two preserved-tree test edits that the base commit left unformatted; no assertion or call changed. |

The peephole is the sequence `PUSH_CONST a; PUSH_CONST b; ADD` collapsing to one
`PUSH_CONST (a op b)`. No opcode or `.rbc` format change was made, so the
format version stays `6` and every existing file still decodes.

The Rust folder memoizes only nodes that *cannot* fold, not every node. A
left-deep chain with an unfoldable bottom (`1 / 0 + 1 + 1 …`) is therefore still
linear, while a fully literal expression is folded from its root in one walk and
emitted as one constant. The stage-2 folder reaches the same bound without a
per-node memo: `fold_num` returns the fold result of each side, a binary node
keeps both in `["none", left, right]`, and `compile_expr` hands those results to
its children. Compiling therefore consumes the one post-order walk that produced
them instead of re-folding the left subtree at every ancestor. The optional third
argument to `bootstrap/compiler.rb` writes the `fold_num` call count, and
`stage2_walks_a_deep_unfoldable_chain_once` pins it to the linear bound at
`MAX_NESTING_DEPTH`.

Recording the phase in `docs/PERFORMANCE_HISTORY.md` inserted one table row and
moved the phase-178 Cranelift row from line 29 to line 30. `NATIVE.md` and the
citation list in `src/bytecode/format.rs` name that coordinate, so both were
updated together; this is the same two-coordinate correction Phase 122 made when
an unrelated commit shifted the same table.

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
| edge_nested_literal_arithmetic_folds_to_a_single_constant | nesting: a nested parenthesised tree emits no arithmetic opcode and folds to one constant |
| edge_text_concatenation_is_not_folded | unicode / type: `"héllo" + "世界"` stays a run-time `ADD` and prints the joined text |
| edge_non_folding_literal_condition_keeps_evaluation_and_failure | failure: `if 1 / 0 then` keeps its `DIV` and `JUMP_IF_FALSE`, faults before either branch, and reports `Division by zero` |
| edge_comparison_condition_is_not_pruned_as_a_literal | boundary: a comparison is not a literal `yes`/`no`, so it keeps its `GREATER` and `JUMP_IF_FALSE` |
| stage2_walks_a_deep_unfoldable_chain_once | resource / nesting: the stage-2 folder enters `fold_num` linearly in the maximum-depth left-deep chain whose bottom cannot fold, where re-walking an ancestor would be quadratic |

Edge-case matrix:

| Row | Status |
|---|---|
| empty | N/A — the change is arithmetic on literals; empty text/list/record expressions have no literal arithmetic to fold |
| singleton | covered by `constant_expressions_fold_at_compile_time` (one binary expression) |
| boundary | covered by `unreachable_literal_if_branches_are_pruned` and the zero-divisor test |
| out_of_bounds | N/A — no indexing or jump-target growth is introduced; pruning emits fewer instructions and no dangling jumps |
| type_mismatch | covered by `edge_text_concatenation_is_not_folded`: a non-numeric `+` is left to the runtime, so its result or error is unchanged |
| numeric_boundary | covered by division/modulo by zero and overflowed/non-finite results |
| unicode | covered by `edge_text_concatenation_is_not_folded`, which concatenates non-ASCII text at run time |
| nesting_recursion | covered by `a_chain_of_literal_arithmetic_folds_to_one_value` and `edge_nested_literal_arithmetic_folds_to_a_single_constant` |
| duplicate_missing_keys | N/A — no record or constant-pool key path changes |
| malformed_input | N/A — the frontend rejects malformed source before codegen; the corpus-family self-host test still passes |
| resource_limit | N/A — folding emits fewer instructions and creates no new recursion or loop |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --all-targets | 3796 passed, 0 failed, across 104 test binaries |
| cargo test --lib | 804 passed, 0 failed |
| cargo test --test phase_150_opt_test | 14 passed, 0 failed |
| cargo test --test bytecode_test | 51 passed, 0 failed |
| cargo test --test bytecode_vm_test | 86 passed, 0 failed |
| cargo test --test differential_test | 85 passed, 0 failed |
| cargo test --test bootstrap_selfhost_test | 51 passed, 0 failed (includes self-compilation fixed point and the stage-2 fold-count test) |
| cargo test --test bootstrap_ship_test | 16 passed, 0 failed |
| cargo test --test disasm_cli_test | 11 passed, 0 failed |
| cargo test --test bytecode_docs_test | 21 passed, 0 failed |
| `../rbops/verify.sh phase-150` | pass — `VERIFY PASS — phase-150`; 3796 passed, 0 failed; examples and modules sweep pass; test policy pass |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-150` | pass — `PREFLIGHT CLEAN — phase-150` |

The full gate read the pipeline's report copy one directory up (still the
previous `3790`) and passed with an under-claim warning against the measured
`3796`; the dispatcher refreshes that copy from this file before the real gate,
where `3796` matches exactly.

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
- The stage-2 folder does not memoize per node; it reuses each side's fold
  result through `compile_expr` instead. That keeps a left-deep chain linear
  without a stable node identity, and `stage2_walks_a_deep_unfoldable_chain_once`
  pins the walk count (65 binary nodes at the 64-level limit, where the old
  re-walk made 2,145) as well as stage 1 == stage 2 bytes.
- The three-argument stage-2 form is diagnostic only. It writes the fold-call
  count after the same compilation the two-argument form performs, so the
  reference bytes are unchanged.
