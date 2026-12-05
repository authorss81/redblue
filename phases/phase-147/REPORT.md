# Phase 147 — Add CLI Bytecode Disassembler & Constant Pool Inspector (`rb disasm`)

## Reproduction (before the change)

```
$ rb dis examples/hello.rb
Error: examples/hello.rb is not a bytecode file; compile it first and disassemble the .rbc
$ echo $?
1
```

The only CLI disassembler was `rb dis <file.rbc>`; it refused source input and
had no `disasm` spelling. The renderer already resolved the constant pool but
never labeled the offsets a jump lands on.

## What changed

| File | Lines | What |
|---|---|---|
| src/bytecode/disasm.rs | +68 −13 | `render_annotated`: same annotated listing plus `Lxxxx:` labels for every in-range jump target and `to Lxxxx` in each jump's comment; `render` keeps its exact previous output |
| src/bytecode/mod.rs | +1 | export `disassemble_annotated` |
| src/lib.rs | +36 −2 | `rb disasm <file.rb|file.rbc>`: compiles `.rb` in memory or decodes `.rbc`, then prints the annotated renderer; `dis <file.rbc>` output unchanged, while bare `rb dis` now prints usage (was an attempt to run a file named `dis`); help updated |
| tests/disasm_cli_test.rs | +353 (new) | CLI and renderer coverage for both inputs, labels, nesting, empty program, end-of-block and singleton-pool labels, missing-path usage for both `dis` and `disasm`, might-fail recoveries, bad constants and bad files |

## Tests added

| Test | Edge class covered |
|---|---|
| disasm_accepts_source_and_bytecode_and_labels_jumps | both inputs; `.rb` vs `.rbc` produce identical text; labeled jumps |
| edge_disasm_empty_program_lists_a_header_and_no_instructions | empty / zero |
| edge_disasm_labels_a_jump_to_the_end_of_a_block | boundary; singleton pool; a jump to `code.len()` renders both `to Lxxxx (end of block)` and the `Lxxxx:  ; end of block` line |
| edge_disasm_without_a_path_prints_usage_and_fails | missing argument; bare `rb disasm` reports usage instead of running a file named `disasm` |
| edge_dis_without_a_path_prints_usage_and_fails | missing argument; bare `rb dis` reports usage instead of running a file named `dis` |
| edge_disasm_nested_closures_show_nested_blocks | nesting / recursion |
| edge_disasm_labels_the_recovery_of_a_might_fail | control flow; a `MIGHT_FAIL` recovery target gets a label |
| edge_disasm_reports_a_might_fail_recovery_outside_its_block | boundary / out of range; a recovery past the block is named, never indexed |
| edge_disasm_reports_an_out_of_range_constant_index | out of bounds (constant 999) |
| edge_disasm_rejects_foreign_and_truncated_bytecode | malformed input; asserts a failure |
| edge_disasm_rejects_a_file_that_is_neither_source_nor_bytecode | malformed input; asserts a failure |

## Edge-case matrix

| Row | Status |
|---|---|
| empty | covered — empty source prints a header and no instructions |
| singleton | covered — a one-constant pool resolves by name and index |
| boundary | covered — jump target at `code.len()` prints as `to Lxxxx (end of block)` and renders the `Lxxxx:  ; end of block` label; a `MIGHT_FAIL` recovery gets a label when in range |
| out_of_bounds | covered — constant 999 and recovery 9999 reported, never indexed |
| type_mismatch | N/A — disassembly does not evaluate values |
| numeric_boundary | N/A — constants are printed, not computed |
| unicode | N/A — no new text parsing; existing constant escaping reused |
| nesting_recursion | covered — closure inside a function prints `main.blocks[0].blocks[0]` |
| duplicate_missing_keys | N/A — no record keys in this surface |
| malformed_input | covered — foreign magic, truncated file, wrong extension all refused |
| resource_limit | N/A — existing heap-based block walk unchanged |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 734 passed, 0 failed |
| cargo test --test disasm_cli_test | 11 passed, 0 failed |
| cargo test --test bytecode_test | 51 passed, 0 failed |
| cargo test --test repl_test | 116 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-147 | pass (preflight clean; build gates skipped) |

## Invariants touched

- None. `rb dis <file.rbc>` output is byte-for-byte unchanged; `rb disasm` is an
  additive surface. Bare `rb dis` now reports usage instead of attempting to run
  a file named `dis`. The `.rbc` format and `Value`/`Error` public APIs are
  untouched.

## Known gaps / follow-ups

- None. (`rb dis` and `rb disasm` with no path now print their file-form usage
  and exit 1 instead of falling through to the file-runner.)
- Full `cargo test --all-targets` was intentionally not run locally per the
  dispatch instructions; the dispatcher runs the full `verify.sh` gate after
  this report.
