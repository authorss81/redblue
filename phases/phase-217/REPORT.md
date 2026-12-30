# Phase 217 — Per-turn scope for loop-body `set` bindings

## What changed
| File | Lines | What |
|---|---|---|
| SPEC.md | +17 −0 | Documents the loop-body binding rule: `for each` / `for ... from` open a fresh per-turn scope, while `while`, `repeat ... times`, and `repeat ... until` do not. |
| src/interpreter.rs | +99 −15 | Tracks the innermost `for each` / `for ... from` turn scope, clears it across function calls, and binds a name first assigned with `set` inside that turn into the turn scope unless an outer local or global binding already exists; refuses a constant rebind before the fresh turn binding can shadow it; records the module body's scope base so a `while`/`repeat` with no enclosing sequence loop writes its body-local name into the module's own scope rather than the discarded transient turn scope, while a function called from a module body writes its fresh names into its own call frame (`max(module_scope_base, frame_scope_base)`) rather than leaking into the module scope, matching the bytecode VM, and falls back to the innermost live local scope if locals were truncated below that base rather than dropping the write; resets the module scope base alongside the other per-run state. |
| src/bytecode/vm.rs | +243 −56 | Resolves a new plain `STORE` in a `for each` / `for ... from` turn to that turn's iteration scope, including `globals_only` frames and child `catch`/`finally` frames lexically inside the loop (following the frame's loop owner while stopping at function and module boundaries), while existing locals and globals keep their targets; `bind` delegates target resolution to `store_target` so rollback and writes agree; tracks a durable module/call local scope on frames so a fresh `set` inside a handler, pattern arm or other transient child scope in a declared module writes to the enclosing module or call scope (matching the tree-walking VM's `durable_scope`) instead of a transient scope that disappears when the handler ends; removes the duplicate `set_var` resolution so a method declaration outside an object body (`DEF_METHOD`) binds through the same `bind`/`store_target` resolution; iterates visible iteration scopes without allocating on every `STORE`; adds `globals_only` regression tests including failed-multiple-assignment rollback. |
| tests/closure_capture_test.rs | +1141 −5 | Rewrites `edge_a_body_local_set_is_read_live_by_both_engines` to the per-turn result and adds both-engine edge tests for `for each`, `for ... from`, missing-after-loop, outer updates, empty, singleton, `skip`/`break`, nested loops, assigning a captured turn-local copy, `while`/`repeat ... times`/`repeat ... until` asymmetry, try/catch/finally handlers, function-call scope clearing and restoration, module boundaries, imported module files, a called function's fresh `set` staying in its own frame rather than the module scope, and constant refusal. |
| tests/constant_test.rs | +1 −0 | Declares the outer `from_loop` binding before the loop so the constant-shadowing test keeps assigning an existing outer binding now that body-first bindings are per-turn. |
| tests/multiple_assignment_test.rs | +88 −0 | Declares the outer `y` binding before the loop so the loop-variable-shadows-constant test keeps asserting the same result under per-turn body-local bindings, and adds both-engine multiple-assignment per-turn tests. |
| tests/phase_187_escape_test.rs | +1 −0 | Declares the outer `out` binding before the loop so the SRA loop-variable shadowing test keeps its post-loop read now that body-first `set` bindings are per-turn. |
| tests/stdlib_signature_docs_test.rs | +3 −3 | Advances the SPEC.md pointer for the `finally` cleanup block from line 1289 to 1306 after the new loop-binding section shifted it, keeping the documentation-ordering test intact. |
| tests/doc_blocks_runs.txt, tests/doc_blocks_fragments.txt, tests/doc_blocks_known_fail.txt | +67 −70 | Moves the SPEC.md block keys past the 17-line loop-binding section added to SPEC.md so every documentation block stays classified. |

## Tests added
| Test | Edge class covered |
|---|---|
| `edge_a_body_local_set_is_read_live_by_both_engines` (rewritten) | per-turn closure capture instead of late binding |
| `edge_body_local_for_each_closures_capture_each_turn` | finding reproduction, `for each` on both engines |
| `edge_body_local_for_range_closures_capture_each_turn` | `for ... from` per-turn capture |
| `edge_body_local_set_is_not_visible_after_the_loop` | failure assertion: `Unknown variable` after loop on both engines |
| `edge_body_local_set_updates_an_enclosing_binding` | assignment to an existing outer binding |
| `edge_body_local_empty_iterable_runs_no_turn` | empty iterable |
| `edge_body_local_singleton_turn_captures_its_closure` | singleton turn |
| `edge_body_local_skip_and_break_turns_capture_their_own_value` | `skip` / `break` turn transitions |
| `edge_body_local_nested_loops_capture_their_own_turns` | nested loops |
| `edge_body_local_closure_reads_and_assigns_its_turn_copy` | closure reads and assigns its captured turn-local copy |
| `edge_body_local_while_inside_for_each_closures_share_the_turn_scope` | `while` inside `for each` shares the enclosing turn scope on both engines |
| `edge_body_local_repeat_times_inside_for_each_shares_turn_scope` | `repeat ... times` inside `for each` shares the enclosing turn scope on both engines |
| `edge_body_local_repeat_until_inside_for_each_shares_turn_scope` | `repeat ... until` inside `for each` shares the enclosing turn scope on both engines |
| `edge_body_local_top_level_repeat_keeps_body_local_in_enclosing_scope` | top-level `repeat ... times` and `repeat ... until` body-local names belong to enclosing/global scope as documented |
| `edge_body_local_repeat_inside_for_each_is_gone_after_outer_loop` | failure assertion: `repeat ... times`/`until` body-local name is `Unknown variable` after its enclosing `for each` loop on both engines |
| `edge_body_local_try_catch_finally_inside_for_each_shares_turn_scope` | `try`/`catch`/`finally` child frames inside `for each` share the turn scope on both engines |
| `edge_body_local_try_handler_name_is_gone_after_outer_loop` | failure assertion: `catch`/`finally` body-local name is `Unknown variable` after its enclosing `for each` loop on both engines |
| `edge_body_local_function_call_inside_for_each_clears_and_restores_turn_scope` | function called inside `for each` does not write into caller turn scope and caller turn scope is restored after the call on both engines |
| `edge_body_local_for_each_inside_while_captures_each_turn` | `for each` inside `while` still opens its own per-turn scope on both engines |
| `edge_body_local_module_declared_inside_a_loop_keeps_its_boundary` | failure assertion: module declared inside a loop keeps its module boundary and body-local name does not enter the enclosing turn scope |
| `edge_body_local_loop_in_a_declared_module_stays_per_turn` | per-turn body-local capture in a declared module and failure assertion that the name does not exist outside it |
| `edge_body_local_loop_in_an_imported_module_file_captures_each_turn` | imported module file whose exported function returns closures captured per turn, called by importer; failure assertion that the body-local name does not leak into importer globals |
| `edge_body_local_while_inside_for_each_in_a_declared_module_stays_per_turn` | `while` inside `for each` in a declared module body writes into the enclosing turn scope on both engines |
| `edge_body_local_while_inside_for_each_in_an_imported_module_file_stays_per_turn` | `while` inside `for each` in an imported module file's exported function writes into the enclosing turn scope on both engines |
| `edge_body_local_while_in_a_declared_module_keeps_body_local_in_module_scope` | `while`, `repeat ... times`, and `repeat ... until` directly in a declared module body with no enclosing sequence loop keep body-local names in the module scope on both engines; failure assertion: the name does not leak into importer globals |
| `edge_body_local_function_called_from_declared_module_keeps_fresh_set_in_its_frame` | function called from a declared module body writes fresh `set` names into its own call frame (including across a nested `while`) so they do not persist in the module scope on both engines; failure assertion: the module's reader reports `Unknown variable` |
| `edge_body_local_repeat_in_a_declared_module_keeps_body_local_in_module_scope` | `repeat ... times` and `repeat ... until` directly in a declared module body on both engines; direct `expect_err`/`is_err` failure assertions that the body-local name never reaches importer globals |
| `edge_body_local_try_catch_in_a_declared_module_keeps_handler_set_in_module_scope` | `try`/`catch`/`finally` inside a declared module body: fresh `set` in catch and finally handlers survives the handler in the module scope and is readable later in the module body on both engines; failure assertion: handler name does not leak into importer globals |
| `edge_body_local_try_catch_in_a_module_declared_inside_for_each_keeps_handler_set_in_module_scope` | `try`/`catch` inside a declared module written inside a `for each` turn: handler fresh `set` survives in the module scope (not the outer turn scope) and is read after the handler on both engines |
| `edge_body_local_while_in_an_imported_module_file_keeps_body_local_in_enclosing_scope` | imported module file's exported function runs `while`, `repeat ... times`, and `repeat ... until` with no enclosing sequence loop and body-local names survive the loop on both engines |
| `edge_body_local_set_of_a_constant_inside_for_each_still_refuses` | failure assertion: assigning a constant inside `for each` still refuses on both engines |
| `edge_method_declaration_inside_a_module_handler_keeps_its_durable_binding` | finding round 4: a `lru_cache to can` method declared in a declared module's `catch`/`finally` or `while` transient scope binds in the module's durable scope and survives the block on both engines |
| `edge_body_local_set_in_a_declared_module_shadows_a_constant_consistently` | finding round 4: a fresh `set` in a declared module body shadows a program constant or a module-declared constant in the module's own scope on both engines, leaving the program global constant unchanged |
| `a_globals_only_body_local_set_stays_in_the_turn_scope` | failure/side-effect assertion: body-local set does not write module globals |
| `a_globals_only_multiple_assignment_rolls_back_a_body_local_target` | failure assertion: multiple-assignment rollback removes a body-local store when a later target refuses in a `globals_only` frame |
| `edge_multiple_assignment_body_locals_capture_each_turn_on_both_vms` | multiple-assignment body-locals captured per turn on both engines |
| `edge_multiple_assignment_body_local_is_gone_after_the_loop_on_both_vms` | failure assertion: body-local multiple-assignment name is `Unknown variable` after the loop on both engines |
| `edge_multiple_assignment_body_updates_an_outer_binding_on_both_vms` | multiple assignment updates an enclosing binding while its new sibling stays per-turn |

## Edge-case matrix
- empty — covered: `edge_body_local_empty_iterable_runs_no_turn`
- singleton — covered: `edge_body_local_singleton_turn_captures_its_closure`
- boundary — covered: closure copy reads and assignments stay per call/turn; module-file and module-declaration boundaries covered
- out_of_bounds — N/A: no index or positional operation changed
- type_mismatch — N/A: no value type coercion or parameter validation changed
- numeric_boundary — N/A: no arithmetic or numeric parsing changed
- unicode — N/A: variable name resolution is unchanged for non-ASCII names; no text handling changed
- nesting_recursion — covered: `edge_body_local_nested_loops_capture_their_own_turns`, `edge_body_local_while_inside_for_each_closures_share_the_turn_scope`, `edge_body_local_repeat_times_inside_for_each_shares_turn_scope`, `edge_body_local_repeat_until_inside_for_each_shares_turn_scope`, `edge_body_local_try_catch_finally_inside_for_each_shares_turn_scope`, `edge_body_local_function_call_inside_for_each_clears_and_restores_turn_scope`, `edge_body_local_for_each_inside_while_captures_each_turn`, `edge_body_local_while_inside_for_each_in_a_declared_module_stays_per_turn`, `edge_body_local_while_inside_for_each_in_an_imported_module_file_stays_per_turn`, `edge_body_local_while_in_a_declared_module_keeps_body_local_in_module_scope`, `edge_body_local_repeat_in_a_declared_module_keeps_body_local_in_module_scope`, `edge_body_local_try_catch_in_a_declared_module_keeps_handler_set_in_module_scope`, `edge_body_local_try_catch_in_a_module_declared_inside_for_each_keeps_handler_set_in_module_scope`, `edge_body_local_while_in_an_imported_module_file_keeps_body_local_in_enclosing_scope`, `edge_body_local_function_called_from_declared_module_keeps_fresh_set_in_its_frame`
- duplicate_missing_keys — N/A: records and record keys are untouched
- malformed_input — N/A: lexer/parser input handling is untouched
- resource_limit — N/A: no loop/step/call limit changed; body-local scopes are released with the turn

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test` (fast suites, full dispatcher gate) | 5509 passed, 0 failed in the round-4 fast-suite run; the included suites are `--lib --bins` plus every `tests/*.rs` except `differential_test`, `bootstrap_selfhost_test`, and `bootstrap_ship_test` |
| `cargo test --lib -- --test-threads=1` | 1151 passed, 0 failed |
| `cargo test --test doc_blocks_test` | 30 passed, 0 failed |
| `cargo test --lib globals_only_loop_tests` | 5 passed, 0 failed |
| `cargo test --test closure_capture_test` | 67 passed, 0 failed |
| `cargo test --test constant_test` | 20 passed, 0 failed |
| `cargo test --test multiple_assignment_test` | 44 passed, 0 failed |
| `cargo test --test module_system_test` | 84 passed, 0 failed |
| `cargo test --test phase_187_escape_test` | 30 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-217"` | pass (PREFLIGHT CLEAN, exit 0) |

Full `cargo test --all-targets` is left to CI per AGENTS.md; the touched targets above were run after the review fixes.

## Invariants touched
- A name first bound by `set` inside a `for each` or `for ... from` turn now lives in that turn's scope on both engines and is not visible after the loop. Existing outer local/global bindings are still updated in place. `while` and `repeat` do not open a per-turn scope (documented in SPEC.md). No language surface or syntax changed.

## Known gaps / follow-ups
- `while` / `repeat` body-local bindings intentionally share the enclosing sequence-loop turn scope or enclosing scope rather than opening a fresh per-turn scope; pinned in both engines and documented in `SPEC.md`, including a declared module body (module scope) and an imported module file's exported function.
- Declared `module ... end` bodies keep their own module boundary and are not redirected into an enclosing loop turn scope, while a loop opened inside the module body keeps its turn scope even with a nested `while`; pinned by both-engine tests.
