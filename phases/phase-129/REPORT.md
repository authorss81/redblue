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
| bootstrap/compiler.rb | +34 −33 | `parse_statements` loops over statements instead of tail-recursing once per statement; the position and body stay parameters so a nested parse cannot overwrite the containing block's loop state. |
| bootstrap/compiler.rb | +33 −34 | `parse_block_statements` loops for the same reason, with `done` added as a per-frame parameter so the block loop is independent of statement count. |
| tests/bootstrap_selfhost_test.rs | +167 | Pins flat programs above/boundary/the call-depth limit, an empty program, and a nested block whose body is above the limit. |

`MAX_CALL_DEPTH` and `REDBLUE_MAX_CALL_DEPTH` are unchanged. No call-depth limit
was raised or removed; the recursion is gone.

## Tests added

| Test | Edge class covered |
|---|---|
| edge_a_flat_program_above_the_call_depth_limit_compiles_and_runs | boundary / resource_limit: 1,100 flat `say 1` statements compile and `rb vm` prints 1,100 lines |
| edge_a_flat_program_at_the_call_depth_limit_compiles | boundary: exactly `redblue::MAX_CALL_DEPTH` statements |
| edge_last_statement_inside_a_nested_block_compiles | nesting_recursion: 1,100 statements inside `if yes then ... end` |
| edge_an_empty_program_compiles_to_a_runnable_file | empty: zero statements terminates at `eof` and runs |
| edge_an_unclosed_nested_block_is_refused | malformed_input / failure: missing `end` is refused and writes no file |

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
| nesting_recursion | covered (`edge_last_statement_inside_a_nested_block_compiles`) |
| duplicate_missing_keys | N/A: records/keys untouched |
| malformed_input | covered (`edge_an_unclosed_nested_block_is_refused`) |
| resource_limit | covered (statement count past `MAX_CALL_DEPTH`) |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 724 passed, 0 failed |
| cargo test --test bootstrap_selfhost_test | 37 passed, 0 failed (includes stage1 == stage2 self-compilation) |
| cargo test --test bootstrap_ship_test | 16 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-129 | pass |

The full 67-binary `cargo test --all-targets` was not re-run locally because the
dispatcher runs the full `verify.sh` gate immediately after this phase stops.

## Invariants touched

- None. `MAX_CALL_DEPTH`, `REDBLUE_MAX_CALL_DEPTH`, the language surface and the
  emitted bytecode are unchanged; existing byte-for-byte self-compilation tests
  still pass.

## Known gaps / follow-ups

- None.
