# Phase 284 — Migrate bootstrap/ Compiler to Canonical .rbl and Close F-074-01 and F-037-02

## Reproduction (before the change)

The starting tree carried the self-hosted compiler at `bootstrap/compiler.rb` with
`F-074-01` and `F-037-02` open in `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md`. The
remaining recursive list parser reproduced directly under a lowered call-depth
limit:

```bash
cargo test --test bootstrap_selfhost_test edge_a_long_list_literal_compiles_without_a_frame_per_element
```

```text
Error: RuntimeError: Maximum call depth of 64 reached while calling 'token_kind'
  --> bootstrap/compiler.rbl:1018:5
```

The concise reproduction was a 128-item list literal compiled by Stage 2 with
`REDBLUE_MAX_CALL_DEPTH=64`: `parse_list_items` used one call frame per item and
rebuilt the list with `push` on every return. The same recursive `push` pattern
was still present for records, call arguments, callable parameters, imports and
pattern fields. Nested `else if` ladders also left `JUMP` instructions targeting
other unconditional `JUMP`s.

## What changed

| File | Lines | What |
|---|---|---|
| `bootstrap/compiler.rbl` | +426 −271 relative to the starting tree (rename from `compiler.rb`) | Canonical `.rbl` Stage-2 compiler. `parse_statements`, `parse_block_statements`, `parse_list_items`, `parse_record_fields`, `parse_arguments`, `parse_callable_args`, `parse_import_more`, `parse_list_pattern_items` and `parse_record_pattern_fields` iterate in bounded call depth and grow their parameter-owned lists with in-place `append` instead of quadratic `push` copies. `parse_import_more` advances one module (and optional alias) per loop turn so arbitrary import lists compile and trailing commas are refused like Stage 1. `thread_jumps` mirrors the Rust peephole on compiled blocks, including backward-edge and cyclic-chain preservation. |
| `src/bytecode/codegen.rs` | +144 | `thread_jumps` retargets forward `JUMP`/`JUMP_IF_FALSE` chains past unconditional `JUMP`s, preserving loop back-edges, `MIGHT_FAIL` handler boundaries and out-of-range/cyclic targets; direct unit tests cover multi-hop chains, self-jumps, backward edges, out-of-range targets and cycle restore. |
| `src/value.rs` | +16 | Test-only `CycleTestLock::drop` clears per-thread and shared purple handoff buffers while the lock is held, so leftover roots from a finished lib test cannot contaminate the next parallel cycle-registry test. |
| `bootstrap/intern_selftest.rbl` | +2 −2 (rename from `.rb`) | Canonical `.rbl` probe path. |
| `bootstrap/build.sh` | +2 −2 | Build script uses `bootstrap/compiler.rbl` and `bootstrap/intern_selftest.rbl`. |
| `src/bootstrap.rs` | +4 −4 | Stage-2 driver resolves canonical `bootstrap/compiler.rbl`. |
| `src/lib.rs` | +2 −2 | Exported bootstrap path points at `bootstrap/compiler.rbl`. |
| `tests/bootstrap_selfhost_test.rs` | +454 −24 | Regression/edge tests for jump threading, malformed ladders, wide list/record/object/import/call/pattern parsing and 10,000-statement bounded-depth compilation; Stage-1/Stage-2 byte identity asserted in each positive test, plus malformed-tail refusals and deterministic decoded-output checks. |
| `tests/bootstrap_ship_test.rs` | +4 −4 | Bootstrap ship test uses canonical `.rbl` path. |
| `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` | +6 −6 | Marks `F-074-01`, `F-037-02` and `F-343-01` `[RESOLVED]` with the tests and isolation fix that close them. |
| `docs/PERFORMANCE_HISTORY.md` | +53 −7 | Records Phase 284 mechanism, hardware profile, measured timings and byte-identical `.rbc` control. |
| `NATIVE.md`, `README.md` | +1 −1 each | Updated self-hosting path references to `bootstrap/compiler.rbl`. |
| `docs/BOOTSTRAP.md` | +14 −14 | Updated bootstrap ladder commands and descriptions to canonical `.rbl` paths. |
| `docs/FUTURE_ROADMAP_AND_DEFERRED.md` | +12 −12 | Updated self-hosting roadmap references to `bootstrap/compiler.rbl`. |
| `docs/MEMORY_AND_PERFORMANCE.md` | +4 −4 | Updated self-hosting memory/performance references to `bootstrap/compiler.rbl`. |
| `src/interpreter.rs` | +3 −3 | Updated step-budget documentation references to `bootstrap/compiler.rbl`. |
| `src/repl/highlight.rs` | +1 −1 | Highlight-performance fixture includes `bootstrap/compiler.rbl`. |
| `tests/bytecode_vm_test.rs`, `tests/list_append_test.rs`, `tests/list_push_test.rs` | +1 −1 each | Updated comments naming the bootstrap compiler source. |
| `tests/index_words_test.rs` | +4 −4 | Operand/expression table probes read `bootstrap/compiler.rbl`. |
| `tests/phase_156_drop_insertion_test.rs` | +3 −3 | Stage-2 drop-insertion tests use the canonical path and expected diagnostic prefix. |
| `tests/phase_218_module_resolution_visibility_test.rs` | +1 −1 | Stage-2 module visibility tests use the canonical path. |

## Tests added

| Test | Edge class covered |
|---|---|
| `edge_thread_jumps_retargets_a_forward_chain` (`src/bytecode/codegen.rs`) | `F-037-02` / `nesting_recursion`: synthetic forward `JUMP_IF_FALSE`/`JUMP` chain collapses every jump to the final non-jump target. |
| `edge_thread_jumps_leaves_self_and_out_of_range_targets_alone` (`src/bytecode/codegen.rs`) | `out_of_bounds`: self-jump and out-of-range targets are left byte-for-byte unchanged without panicking. |
| `edge_thread_jumps_does_not_retarget_backward_edges` (`src/bytecode/codegen.rs`) | `nesting_recursion`: a backward loop edge targeting a forward `JUMP` stays a backward loop edge. |
| `edge_thread_jumps_restores_original_target_on_cyclic_chain` (`src/bytecode/codegen.rs`) | `malformed_input` / cycle guard: a cyclic jump chain is detected and restored to its original targets. |
| `edge_nested_else_if_ladders_have_no_jump_to_jump_targets` | `F-037-02` / `nesting_recursion`: nested `else if` in main, function, module and test blocks; recursive block scan proves no jump targets another `JUMP`; non-vacuous assertion requires an earlier and later `JUMP` to share a forward destination; Stage 1 and Stage 2 bytes identical. |
| `edge_a_malformed_nested_else_if_ladder_is_refused_without_bytecode` | `F-037-02` / `malformed_input`: Stage 1 returns `Err` and Stage 2 exits non-zero, prints `Error`, and writes no output file. |
| `edge_a_long_list_literal_compiles_without_a_frame_per_element` | `F-074-01` / `resource_limit` / boundary: 128-item list literal compiles in call depth 64 and matches Stage 1 byte-for-byte. |
| `edge_wide_records_and_objects_do_not_exhaust_call_depth` | `F-074-01` / `resource_limit` / `duplicate_missing_keys`: 128-field record literal and 128-member object body compile in call depth 64 and match Stage 1 byte-for-byte. |
| `edge_wide_import_lists_compile_in_bounded_call_depth` | `F-074-01` / `resource_limit` / boundary: 96-module import list with aliases compiles in call depth 64 and matches Stage 1 byte-for-byte. |
| `edge_wide_call_arguments_and_parameters_compile_in_bounded_call_depth` | `F-074-01` / `resource_limit` / boundary: 96-parameter callable and 96-argument call parse in call depth 64 and match Stage 1 byte-for-byte. |
| `edge_wide_list_and_record_patterns_compile_in_bounded_call_depth` | `F-074-01` / `resource_limit` / boundary: 96-element list pattern and 96-field record pattern compile in call depth 64 and match Stage 1 byte-for-byte. |
| `edge_malformed_parser_loop_tails_are_refused_by_both_stages` | `F-074-01` / `malformed_input`: trailing import comma, missing import alias, missing call argument `)`, malformed callable parameter tails, missing list-pattern comma/bracket, and missing record-pattern comma/colon are refused by Stage 1 and Stage 2 without output bytes. |
| `edge_ten_thousand_flat_statements_compile_in_bounded_call_depth` | `F-074-01` / `resource_limit`: 10,000 `skip` statements compile in call depth 64, remain byte-identical to Stage 1, and decode to exactly 10,000 `NOP`/`SKIP` pairs ending on line 10,000 (deterministic linearity proxy; no wall-clock assertion). |

## Required edge-case matrix

| Row | Status |
|---|---|
| empty | Covered by existing `edge_an_empty_program_compiles_to_a_runnable_file`, `edge_source_shapes_are_byte_identical` (`edge_empty`, empty text) and Stage-3 awkward-shape empty program. |
| singleton | Covered by existing `edge_a_single_statement_program_compiles` and Stage-2 `edge_source_shapes_are_byte_identical` scalar/singleton shapes; list/record loops iterate once on single-item inputs. |
| boundary | Covered by call-depth-64 boundary tests for 128-item list, 128-field record, 128-member object, 96-module import list, 96-parameter/argument call, 96-element list pattern, 96-field record pattern, nested ladder and 10,000 flat statements; both sides of parser loop termination (closing delimiter and missing delimiter) are exercised. |
| out_of_bounds | Covered by `edge_thread_jumps_leaves_self_and_out_of_range_targets_alone` and `edge_thread_jumps_restores_original_target_on_cyclic_chain`: jump targets at `0`, past the instruction count and cyclic chains are left unchanged without panicking; all decoded threaded blocks assert in-range targets. |
| type_mismatch | N/A: AST/value runtime types are untouched; parser still refuses non-identifier record field names through the same `expected a field name` path. |
| numeric_boundary | N/A: numeric semantics are unchanged; `thread_jumps` uses 0-based instruction indices with checked `< length` bounds and leaves cycles/out-of-range targets alone. |
| unicode | N/A: lexer/string decoding is unchanged; existing `edge_source_shapes_are_byte_identical` and `edge_stage2_utf8_statement_columns_match_stage1` pin UTF-8 behavior. |
| nesting_recursion | Covered by nested `else if` ladder fixture in every block kind, nested list/record pattern tests, direct `thread_jumps` chain/cycle unit tests, and the record field helper receiving the field key as a parameter so nested literal parsing cannot overwrite the outer field name. |
| duplicate_missing_keys | Covered by existing `edge_source_shapes_are_byte_identical` (`edge_duplicate_and_missing_keys`, repeated key and missing field) plus new `edge_wide_records_and_objects_do_not_exhaust_call_depth`; record field accumulation preserves declaration order. |
| malformed_input | Covered by `edge_a_malformed_nested_else_if_ladder_is_refused_without_bytecode` and `edge_malformed_parser_loop_tails_are_refused_by_both_stages` (import, call arguments, callable parameters, list/record patterns), plus existing malformed statement/corpus refusal tests. |
| resource_limit | Covered by `edge_ten_thousand_flat_statements_compile_in_bounded_call_depth`, `edge_a_long_list_literal_compiles_without_a_frame_per_element`, `edge_wide_records_and_objects_do_not_exhaust_call_depth`, `edge_wide_import_lists_compile_in_bounded_call_depth`, `edge_wide_call_arguments_and_parameters_compile_in_bounded_call_depth` and `edge_wide_list_and_record_patterns_compile_in_bounded_call_depth` under `REDBLUE_MAX_CALL_DEPTH=64`. |

## Gates

| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --lib` | default parallel run (repeated 4x): 1205 passed, 0 failed, 0 ignored |
| `cargo test --test bootstrap_selfhost_test edge_nested_else_if_ladders_have_no_jump_to_jump_targets` | 1 passed, 0 failed |
| `cargo test --test bootstrap_selfhost_test edge_wide_import_lists_compile_in_bounded_call_depth` | 1 passed, 0 failed |
| `cargo test --test bootstrap_selfhost_test edge_wide_call_arguments_and_parameters_compile_in_bounded_call_depth` | 1 passed, 0 failed |
| `cargo test --test bootstrap_selfhost_test edge_wide_list_and_record_patterns_compile_in_bounded_call_depth` | 1 passed, 0 failed |
| `cargo test --test bootstrap_selfhost_test edge_malformed_parser_loop_tails_are_refused_by_both_stages` | 1 passed, 0 failed |
| `cargo test --test bootstrap_selfhost_test edge_ten_thousand_flat_statements_compile_in_bounded_call_depth` | 1 passed, 0 failed |
| `cargo test --test bootstrap_selfhost_test edge_a_long_list_literal_compiles_without_a_frame_per_element` | 1 passed, 0 failed |
| `cargo test --test bootstrap_selfhost_test edge_wide_records_and_objects_do_not_exhaust_call_depth` | 1 passed, 0 failed |
| `cargo test --test bootstrap_selfhost_test edge_a_malformed_nested_else_if_ladder_is_refused_without_bytecode` | 1 passed, 0 failed |
| `cargo test --test bytecode_test --test loop_instruction_test` | 53 passed + 12 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-284"` | PREFLIGHT CLEAN |

## Invariants touched

- None. `MAX_CALL_DEPTH`, `REDBLUE_MAX_CALL_DEPTH`, the grammar, public `Value`
  and error variants, and `.rbl` source handling are unchanged. Stage-1 and
  Stage-2 bytecode remain byte-identical on the new and existing fixtures.

## Known gaps / follow-ups

- None in phase-284 scope. The `F-343-01` cycle-registry test isolation race is
  fixed in `CycleTestLock::drop`, and the default parallel `cargo test --lib`
  run is green without `--test-threads=1` (1205 passed, 0 failed, 4 consecutive
  runs). No follow-ups remain.
