# Phase 284 — Migrate bootstrap/ Compiler to Canonical .rbl, Close F-074-01 and F-037-02, and Isolate F-343-01 Cycle-Registry Tests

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
| `bootstrap/compiler.rbl` | +419 −277 relative to the starting tree (rename from `compiler.rb`) | Canonical `.rbl` Stage-2 compiler. `parse_statements`, `parse_block_statements`, `parse_list_items`, `parse_record_fields`, `parse_arguments`, `parse_callable_args`, `parse_import_more`, `parse_list_pattern_items` and `parse_record_pattern_fields` iterate in bounded call depth and grow their parameter-owned lists with in-place `append` instead of quadratic `push` copies. `parse_import_more` advances one module (and optional alias) per loop turn so arbitrary import lists compile and trailing commas are refused like Stage 1. `thread_jumps` mirrors the Rust peephole on compiled blocks, including backward-edge and cyclic-chain preservation; both mirrors follow only strictly forward `JUMP`s and treat only a terminal back-edge into the chain as cyclic. Compiler-emitted arguments are non-negative instruction indices matching Rust's `u32`, so the unreachable negative-target arms were removed instead of leaving untestable dead branches in the mirror. The now-dead `is_expression_statement`/`is_statement_keyword` helpers from the old non-exclusive dispatch are removed. |
| `src/bytecode/codegen.rs`, `src/bytecode/mod.rs` | +166 | `thread_jumps` retargets forward `JUMP`/`JUMP_IF_FALSE` chains past unconditional `JUMP`s, preserving loop back-edges, `MIGHT_FAIL` handler boundaries and out-of-range/cyclic targets; module bodies (compiled outside `Compiler::block`) now run the same `thread_jumps` pass so nested `else if` inside a `module` body is threaded too. `thread_jumps` also returns immediately without allocating its scan vectors when a block contains no `JUMP`/`JUMP_IF_FALSE` instruction. Direct unit tests cover multi-hop chains, self-jumps, backward edges, out-of-range targets and cycle restore; `thread_jumps_for_test` exposes the same pass to the Stage-2 mirror comparison test. |
| `src/value.rs` | test-only isolation; working tree diff 679 lines (+251 added / −30 removed non-whitespace) | Test-only `F-343-01` isolation fix. Correct root cause: `purple_roots_buffered()` counts this thread's `THREAD_PURPLE_STATE` plus `SHARED_PURPLE_BUFFER`, and the leaking path is `ThreadPurpleState::drop` (src/value.rs:6334-6342) → `flush_buffer_to_shared` at libtest worker-thread teardown, not `ThreadCycleRegistry::drop` (which only `publish_registry`s a staged `pending` node into `CYCLE_REGISTRIES` and never touches purple buffers). CI log trace (`fast` job at 07:22:53): `edge_repeated_unique_mutations_keep_registry_and_purple_buffer_bounded` finished at 53.8335Z while still holding two purple roots in its thread-local buffer; its guard released before the libtest thread exited, so `ThreadPurpleState::drop` flushed those two roots into `SHARED_PURPLE_BUFFER` during the next serialized test `edge_step_compacts_dead_roots_after_a_parked_sweep`, whose final `purple_roots_buffered() == 0` assertion observed `left: 2` (07:22:53.8365Z). Production `purple_handoff_allowed()` remains `true`; in `cfg(test)` it is opt-in per thread and false by default, so unguarded libtest workers never publish teardown or bounded-step roots into `SHARED_PURPLE_BUFFER`. Non-opted guarded tests keep deferred roots in their own private buffer for same-thread continuation, and the deliberate child-thread handoff tests call `enable_purple_handoff_for_thread()` inside the child thread to exercise the production publication path explicitly. Isolation is an explicit test invariant in `cycle_test_lock()`: it records the last test owner, asserts `SHARED_PURPLE_BUFFER` is empty at acquisition (panicking with the owning test's name and draining the leaked roots so later tests do not cascade), and `CycleTestLock::drop` reports the owning test with its own thread name and leaked root count whenever either this thread's private buffer or `SHARED_PURPLE_BUFFER` is non-empty (unless the thread opted into deliberate handoff), draining the leaked roots so a single leak fails exactly once and does not cascade. `CycleTestLock::drop` suppresses that panic while the test body is already unwinding (`std::thread::panicking()`), so a real assertion failure is reported as itself instead of a drop-time double panic aborting the libtest process; every lock it touches (`CYCLE_TEST_SERIAL`, `CYCLE_TEST_OWNER`, `SHARED_PURPLE_BUFFER`) recovers from poisoning. Guarded tests that previously left ordinary buffered candidates behind now collect their own roots at the end of their scope. No production cycle/collection behavior changed. |
| `bootstrap/intern_selftest.rbl` | +2 −2 (rename from `.rb`) | Canonical `.rbl` probe path. |
| `bootstrap/thread_jumps_selftest.rbl` | new test probe fragment | Drives the actual Stage-2 `thread_jumps` mirror with hand-built forward, cyclic, backward-edge, end-sentinel and out-of-range decoded instruction lists so the normally unreachable restore branches are exercised and compared instruction-for-instruction with the Rust `thread_jumps`. |
| `bootstrap/build.sh` | +2 −2 | Build script uses `bootstrap/compiler.rbl` and `bootstrap/intern_selftest.rbl`. |
| `src/bootstrap.rs` | +4 −4 | Stage-2 driver resolves canonical `bootstrap/compiler.rbl`. |
| `src/lib.rs` | +2 −2 | Exported bootstrap path points at `bootstrap/compiler.rbl`. |
| `tests/bootstrap_selfhost_test.rs` | +490 −55 | Regression/edge tests for jump threading, malformed ladders, wide list/record/object/import/call/pattern parsing and 10,000-statement bounded-depth compilation; Stage-1/Stage-2 byte identity asserted in each positive test, plus malformed-tail refusals and deterministic decoded-output checks. The nested-ladder fixture now places the ladder directly in `main`, a function, a `module` body and a `test` block; the test walks every decoded block, asserts each kind exists, requires the collapsed earlier/later `JUMP` shape in every block, and scans every block for jump-to-jump targets. |
| `tests/bootstrap_ship_test.rs` | +4 −4 | Bootstrap ship test uses canonical `.rbl` path. |
| `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` | +6 −6 | Marks `F-074-01`, `F-037-02` and `F-343-01` `[RESOLVED]` with the tests and isolation fix that close them. |
| `docs/PERFORMANCE_HISTORY.md` | +53 −7 | Records Phase 284 mechanism, hardware profile, measured timings and byte-identical `.rbc` control. |
| `NATIVE.md`, `README.md` | +1 −1 each | Updated self-hosting path references to `bootstrap/compiler.rbl`. |
| `docs/BOOTSTRAP.md` | +14 −14 | Updated bootstrap ladder commands and descriptions to canonical `.rbl` paths. |
| `docs/FUTURE_ROADMAP_AND_DEFERRED.md` | +12 −12 | Updated self-hosting roadmap references to `bootstrap/compiler.rbl`. |
| `docs/MEMORY_AND_PERFORMANCE.md` | +4 −4 | Updated self-hosting memory/performance references to `bootstrap/compiler.rbl`. |
| `src/interpreter.rs` | +8 −3 semantically; working tree diff is 589 lines including `rustfmt` re-indentation | Updated step-budget documentation references to `bootstrap/compiler.rbl`; guarded interpreter tests that run source on a sized interpreter worker thread wrap their bodies and drain their own shared purple handoff roots with `crate::value::collect_cycles()` at the end so the serialized cycle-test lock's own-drop guard sees an empty buffer. All working-tree hunks are inside `#[cfg(test)]` (first at line 7474, first hunk at 7529); no production behavior changed. |
| `src/bytecode/vm.rs` | test-only isolation; working tree diff 579 lines (+33 non-whitespace) | Wrapped guarded `cycle_test_lock()` test bodies in a block scope and call `crate::value::collect_cycles()` after the test locals drop so the new `CycleTestLock::drop` invariant is satisfied; the remaining diff is `rustfmt` re-indentation from the scope wrapper. First hunk is at line 10512 after the first `#[cfg(test)]` at 10451; no production code changed. |
| `src/channel.rs` | test-only isolation; working tree diff 444 lines (+30 non-whitespace) | Same guarded-test block scope plus `collect_cycles()` drain; first hunk at 1411 after `#[cfg(test)]` at 1302; no production code changed. |
| `src/fiber.rs` | test-only isolation; working tree diff 43 lines (+3 non-whitespace) | Same guarded-test block scope plus `collect_cycles()` drain; first hunk at 867 after `#[cfg(test)]` at 736; no production code changed. |
| `src/runtime.rs` | test-only isolation; working tree diff 321 lines (+15 non-whitespace) | Same guarded-test block scope plus `collect_cycles()` drain; first hunk at 8500 after `#[cfg(test)]` at 340; no production code changed. |
| `src/repl/mod.rs` | test-only isolation; working tree diff 1815 lines (+105 non-whitespace) | Same guarded-test block scope plus `collect_cycles()` drain in REPL test bodies; this file was not `rustfmt`-clean at `HEAD`, so formatting the touched test code also empirically re-flowed existing test lines. First hunk at 5922 after `#[cfg(test)]` at 5794; no production code changed. |
| `src/repl/render.rs` | test-only isolation; working tree diff 77 lines (+9 non-whitespace) | Same guarded-test block scope plus `collect_cycles()` drain; first hunk at 1269 after `#[cfg(test)]` at 867; no production code changed. |
| `src/repl/weight.rs` | test-only isolation; working tree diff 267 lines (+27 non-whitespace) | Same guarded-test block scope plus `collect_cycles()` drain; first hunk at 629 after `#[cfg(test)]` at 574; no production code changed. |
| `src/repl/highlight.rs` | +1 −1 | Highlight-performance fixture includes `bootstrap/compiler.rbl`. |
| `tests/bytecode_vm_test.rs`, `tests/list_append_test.rs`, `tests/list_push_test.rs` | +1 −1 each | Updated comments naming the bootstrap compiler source. |
| `tests/index_words_test.rs` | +4 −4 | Operand/expression table probes read `bootstrap/compiler.rbl`. |
| `tests/phase_156_drop_insertion_test.rs` | +3 −3 | Stage-2 drop-insertion tests use the canonical path and expected diagnostic prefix. |
| `tests/phase_218_module_resolution_visibility_test.rs` | +1 −1 | Stage-2 module visibility tests use the canonical path. |

### Working-tree diff audit

The complete `git diff --stat` of the working tree at the end of round 2 is:

```text
 docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md |    4 +-
 phases/phase-284/REPORT.md           |   21 +-
 src/bytecode/codegen.rs              |   11 +
 src/bytecode/vm.rs                   |  579 ++++++-----
 src/channel.rs                       |  444 +++++----
 src/fiber.rs                         |   43 +-
 src/interpreter.rs                   |  589 +++++------
 src/repl/mod.rs                      | 1815 ++++++++++++++++++----------------
 src/repl/render.rs                   |   77 +-
 src/repl/weight.rs                   |  267 ++---
 src/runtime.rs                       |  321 +++---
 src/value.rs                         |  507 ++++++----
 tests/bootstrap_selfhost_test.rs     |  108 ++++++++++++++++-----------
```

Every working-tree hunk in `vm.rs`, `channel.rs`, `fiber.rs`, `interpreter.rs`,
`repl/mod.rs`, `repl/render.rs`, `repl/weight.rs`, `runtime.rs` and the existing
test hunks of `value.rs` was inspected with `git diff -w`: all of them are inside
each file's `#[cfg(test)]` region (verified by comparing the first `@@` hunk line
against the first `#[cfg(test)]` line: `vm.rs` 10512 > 10451, `channel.rs`
1411 > 1302, `fiber.rs` 867 > 736, `interpreter.rs` 7529 > 7474, `repl/mod.rs`
5922 > 5794, `repl/render.rs` 1269 > 867, `repl/weight.rs` 629 > 574,
`runtime.rs` 8500 > 340, `value.rs` 4776 > 4309). The non-whitespace diff
(`git diff -w --stat`) is +423/-71: guarded tests are wrapped in a block scope
and end with `crate::value::collect_cycles()` so the new `CycleTestLock::drop`
own-drop invariant is satisfied; the remaining full-stat churn is `rustfmt`
re-indentation of those test bodies (and the pre-existing unformatted
`src/repl/mod.rs` test module). No production code, VM semantics, channel
semantics, fiber semantics or runtime behavior changed in those files, and no
unrelated feature work is carried in the working tree.

## Tests added

| Test | Edge class covered |
|---|---|
| `edge_thread_jumps_retargets_a_forward_chain` (`src/bytecode/codegen.rs`) | `F-037-02` / `nesting_recursion`: synthetic forward `JUMP_IF_FALSE`/`JUMP` chain collapses every jump to the final non-jump target. |
| `edge_thread_jumps_leaves_self_and_out_of_range_targets_alone` (`src/bytecode/codegen.rs`) | `out_of_bounds`: self-jumps, initial out-of-range targets, and a forward chain ending at an out-of-range `JUMP` target are left byte-for-byte unchanged without panicking. |
| `edge_thread_jumps_does_not_retarget_backward_edges` (`src/bytecode/codegen.rs`) | `nesting_recursion`: a backward loop edge targeting a forward `JUMP` stays a backward loop edge. |
| `edge_thread_jumps_restores_original_target_on_cyclic_chain` (`src/bytecode/codegen.rs`) | `malformed_input` / cycle guard: a cyclic jump chain is detected and restored to its original targets. |
| `edge_thread_jumps_chain_ending_on_unrelated_back_edge` (`src/bytecode/codegen.rs`) | `nesting_recursion` / `out_of_bounds`: a forward jump chain ending on a backward `JUMP` whose destination is outside the chain threads into that back-edge while the back-edge keeps its original target; only a terminal back-edge into the chain itself is cyclic. |
| `edge_nested_else_if_ladders_have_no_jump_to_jump_targets` | `F-037-02` / `nesting_recursion`: nested `else if` directly in main, function, module and test blocks; the decoded block tree is walked explicitly, proving each block kind is present, each block has an earlier and later `JUMP` sharing a forward destination (including the end-of-block sentinel), and no block has a jump targeting another `JUMP`; Stage 1 and Stage 2 bytes identical. |
| `edge_a_malformed_nested_else_if_ladder_is_refused_without_bytecode` | `F-037-02` / `malformed_input`: Stage 1 returns `Err` and Stage 2 exits non-zero, prints `Error`, and writes no output file. |
| `edge_a_long_list_literal_compiles_without_a_frame_per_element` | `F-074-01` / `resource_limit` / boundary: 128-item list literal compiles in call depth 64 and matches Stage 1 byte-for-byte. |
| `edge_wide_records_and_objects_do_not_exhaust_call_depth` | `F-074-01` / `resource_limit` / `duplicate_missing_keys`: 128-field record literal and 128-member object body compile in call depth 64 and match Stage 1 byte-for-byte. |
| `edge_wide_import_lists_compile_in_bounded_call_depth` | `F-074-01` / `resource_limit` / boundary: 96-module import list with aliases compiles in call depth 64 and matches Stage 1 byte-for-byte. |
| `edge_wide_call_arguments_and_parameters_compile_in_bounded_call_depth` | `F-074-01` / `resource_limit` / boundary: 96-parameter callable and 96-argument call parse in call depth 64 and match Stage 1 byte-for-byte. |
| `edge_wide_list_and_record_patterns_compile_in_bounded_call_depth` | `F-074-01` / `resource_limit` / boundary: 96-element list pattern and 96-field record pattern compile in call depth 64 and match Stage 1 byte-for-byte. |
| `edge_malformed_parser_loop_tails_are_refused_by_both_stages` | `F-074-01` / `malformed_input`: trailing import comma, missing import alias, missing call argument `)`, malformed callable parameter tails, missing list-pattern comma/bracket, and missing record-pattern comma/colon are refused by Stage 1 and Stage 2 without output bytes. |
| `edge_ten_thousand_flat_statements_compile_in_bounded_call_depth` | `F-074-01` / `resource_limit`: 10,000 `skip` statements compile in call depth 64, remain byte-identical to Stage 1, and decode to exactly 10,000 `NOP`/`SKIP` pairs ending on line 10,000 (deterministic linearity proxy; no wall-clock assertion). |
| `edge_test_thread_teardown_publishes_through_the_production_handoff` (`src/value.rs`) | `F-343-01` / `resource_limit`: an un-opted child test thread's teardown leaves `SHARED_PURPLE_BUFFER` empty, while a child thread that opts into deliberate handoff publishes its buffered root (`purple_roots_buffered() == 1`) and the collection drains it back to 0. |
| `edge_guard_drop_is_silent_while_the_test_body_is_unwinding` (`src/value.rs`) | `F-343-01` / failure channel: a guarded test body that panics preserves the original failure message instead of a drop-time double panic, clears its leaked roots during unwind, and a subsequent guarded acquisition recovers the poisoned serial lock. |
| `edge_child_thread_deferred_roots_enter_shared_queue_and_busy_step_refuses` (`src/value.rs`) | `F-343-01` / `resource_limit`: a busy collector still refuses a bounded step with `Err(CycleSweepError::Busy)`; a child thread's parked step hands its deferred live root to the shared queue (`purple_roots_buffered() == 1`) and the explicit drain empties it. |
| `edge_guarded_deliberate_handoff_keeps_private_roots_without_panicking` (`src/value.rs`) | `F-343-01` / `resource_limit`: a thread holding `cycle_test_lock()` that opts into deliberate handoff retains its buffered private root after the guard drops without panicking, keeps it out of `SHARED_PURPLE_BUFFER` during the guarded lifetime, and can still drain it in cleanup. |
| `edge_guarded_thread_without_opt_in_discards_and_clears_private_leak` (`src/value.rs`) | `F-343-01` / `resource_limit`: a guarded thread that did NOT opt in has its private root discarded and counted by guard teardown, keeps it out of `SHARED_PURPLE_BUFFER`, and clears the private buffer so later tests do not cascade. |
| `edge_guarded_deliberate_handoff_still_reports_shared_leak` (`src/value.rs`) | `F-343-01` / `resource_limit` / failure channel: opting into deliberate handoff exempts only the private buffer; a root leaked directly into `SHARED_PURPLE_BUFFER` still panics and is cleared. |
| `edge_stage2_thread_jumps_mirror_matches_rust_on_cycles_and_out_of_range_targets` (`tests/bootstrap_selfhost_test.rs`) | `F-037-02` / `malformed_input`: drives the actual Stage-2 `thread_jumps` mirror through `bootstrap/thread_jumps_selftest.rbl` with hand-built decoded blocks covering cyclic chains, out-of-range targets, self/backward edges, unrelated back-edges and the end sentinel, and asserts every output instruction matches the Rust `thread_jumps`. |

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
| `cargo test --lib` | 1224 passed, 0 failed, 0 ignored |
| `cargo test --lib doc_link_tests::doc_links_resolve_to_public_items` | 1 passed, 0 failed |
| `cargo test --lib value::cycle_registry_tests` | 62 passed, 0 failed |
| `cargo test --lib edge_guarded_` | 3 passed, 0 failed (guarded deliberate-handoff and leak-reporting tests) |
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

- None in phase-284 scope. Resuming on top of phase-345 merged both cycle-test
  isolation intents: phase-345's sealed guard, discarded-root accounting,
  `flush_for_handoff`, and registry-teardown suppression are retained alongside
  phase-284's opt-in test-thread purple handoff, owner-named shared-queue leak
  checks, and guarded-test cleanup. Production handoff remains unconditional;
  in `cfg(test)` it is opt-in per thread and guard teardown discards private
  roots while reporting any shared-queue leak. The merge also removed the
  `enable_purple_handoff_for_thread` intra-doc link from a production doc
  comment that is compiled without `cfg(test)`, fixing the private-doc gate.
  No follow-ups remain.
