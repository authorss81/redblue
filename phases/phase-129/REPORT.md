# Phase 129 — Make the self-hosted compiler parse a flat program of 1,000+ statements

## Reproduction (before the change)

```bash
python3 -c "print('say 1\n'*1100, end='')" > target/tmp/many129.rb
./target/debug/rb run bootstrap/compiler.rb target/tmp/many129.rb target/tmp/many129.rbc
```

Exact wrong output, after 1m31s:

```
Error: RuntimeError: Maximum call depth of 1000 reached while calling 'token_kind'
  --> bootstrap/compiler.rb:777:5
```

## What changed

| File | Lines | What |
|---|---|---|
| bootstrap/compiler.rb | +39 −35 | `parse_statements` and `parse_block_statements` loop over statements instead of tail-recursing once per statement; the position/body (and `done` for blocks) stay parameters so a nested parse cannot overwrite the containing block's loop state. The comment states that every iteration advances `pos`, so the loop is count-independent and terminates at `eof`, at the limit and beyond it. |
| tests/bootstrap_selfhost_test.rs | +554 | Pins flat programs above/at/one-past/below the call-depth limit, an empty program, comments and blank lines, nested blocks whose body is above and one-past the limit, byte identity with stage 1, statement order across the boundary, malformed tails that must be refused, a last statement that is itself a block, a block before the flat tail, sibling blocks after the limit, and a stray `end`. |

`MAX_CALL_DEPTH` and `REDBLUE_MAX_CALL_DEPTH` are unchanged. No call-depth limit
was raised or removed; the recursion is gone.

## Tests added

| Test | Edge class covered |
|---|---|
| edge_a_flat_program_above_the_call_depth_limit_compiles_and_runs | boundary / resource_limit: 1,100 flat `say 1` statements compile and `rb vm` prints 1,100 lines |
| edge_a_flat_program_at_the_call_depth_limit_compiles | boundary: exactly `redblue::MAX_CALL_DEPTH` statements |
| edge_a_flat_program_one_past_the_call_depth_limit_compiles | boundary: exactly `redblue::MAX_CALL_DEPTH + 1` statements, the smallest program that used to fail |
| edge_a_nested_block_one_statement_past_the_limit_compiles | nesting_recursion / boundary: `MAX_CALL_DEPTH + 1` statements inside `if yes then ... end` |
| edge_a_flat_program_with_a_malformed_tail_at_the_limit_is_refused | malformed_input / failure: an unterminated string after `MAX_CALL_DEPTH` valid statements is refused and writes no file |
| edge_last_statement_inside_a_nested_block_compiles | nesting_recursion: 1,100 statements inside `if yes then ... end` |
| edge_an_empty_program_compiles_to_a_runnable_file | empty: zero statements terminates at `eof` and runs |
| edge_an_unclosed_nested_block_is_refused | malformed_input / failure: missing `end` is refused and writes no file |
| edge_a_flat_program_above_the_limit_is_byte_identical_to_stage_one | boundary / byte identity: 1,100 flat statements emit exactly the Rust frontend's `.rbc` |
| edge_a_single_statement_program_compiles | singleton: one statement takes the loop once and stops at `eof` |
| edge_a_flat_program_with_comments_and_blank_lines_compiles | malformed/lexer-adjacent: 1,100 statements separated by comments and blank lines stay byte-identical |
| edge_a_flat_program_with_a_malformed_tail_is_refused | malformed_input / failure: an unterminated string after 50 statements is refused and writes no file |
| edge_a_flat_program_above_the_limit_keeps_every_statement_in_order | boundary / resource_limit: 1,100 numbered statements compile and `rb vm` prints every index in order |
| edge_a_flat_program_above_the_limit_ending_in_a_nested_block_compiles | nesting_recursion: 1,100 flat statements followed by a block as the last statement compile and run |
| edge_a_flat_program_above_the_limit_with_an_unclosed_tail_block_is_refused | malformed_input / failure: an unclosed block after 1,100 statements is refused and writes no file |
| edge_a_block_before_the_flat_tail_does_not_truncate_the_program | nesting_recursion / boundary: a block before 1,100 flat statements does not stop the tail from being parsed or run |
| edge_two_sibling_blocks_after_the_limit_keep_each_body | nesting_recursion / loop state: two sibling blocks after 1,100 statements each keep their own body and run in order |
| edge_a_stray_end_after_statements_is_refused | malformed_input / failure: a stray `end` after valid statements is refused and writes no file |

## Required matrix

| Row | Status |
|---|---|
| empty | covered (`edge_an_empty_program_compiles_to_a_runnable_file`) |
| singleton | covered by the existing one-statement compiler tests; this change is about the loop, and the flat limit tests include one statement before the limit |
| boundary | covered (at and above `MAX_CALL_DEPTH`) |
| out_of_bounds | N/A: no indexing/arithmetic surface changed |
| type_mismatch | N/A: no type surface changed |
| numeric_boundary | N/A: no numeric surface changed |
| unicode | N/A: lexer/text handling untouched; existing byte-identity corpus covers source text |
| nesting_recursion | covered (`edge_last_statement_inside_a_nested_block_compiles`, `edge_a_block_before_the_flat_tail_does_not_truncate_the_program`, `edge_two_sibling_blocks_after_the_limit_keep_each_body`) |
| duplicate_missing_keys | N/A: records/keys untouched |
| malformed_input | covered (`edge_an_unclosed_nested_block_is_refused`) |
| resource_limit | covered (statement count past `MAX_CALL_DEPTH`) |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test | 3470 passed, 0 failed |
| ../rbops/verify.sh phase-129 | pass |

A local `cargo test` run over every test binary (including the 2 doc tests)
reported 3472 tests, 0 failures. The `verify.sh` gate reports 3470, because it
excludes the doc tests. The targeted bootstrap suites report 50 tests
(`bootstrap_selfhost_test`, including stage1 == stage2 self-compilation) and
16 tests (`bootstrap_ship_test`), both with 0 failures. `RBOPS_PREFLIGHT=1
../rbops/verify.sh phase-129` reports PREFLIGHT CLEAN.

## Invariants touched

- None. `MAX_CALL_DEPTH`, `REDBLUE_MAX_CALL_DEPTH`, the language surface and the
  emitted bytecode are unchanged; existing byte-for-byte self-compilation tests
  still pass.

## Known gaps / follow-ups

- None.
