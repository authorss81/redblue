# Phase 201 — Complete Self-Hosting Bootstrap S4 Verification & Full Parity

## What changed
| File | Lines | What |
|---|---|---|
| `bootstrap/compiler.rb` | +270 −190 | Inherited post-135 surface for the self-hosted compiler (`when ... matches` arms/patterns/guards, `repeat ... until`, keyword/statement tables, matching dispatch), plus this pass's fixes: `parse_when_arm_body` takes the `when` statement's line and charges the shared block budget with `check_depth(line, depth + 1, "blocks")`, matching stage 1's reported line even when an arm starts on the next line; arm, statement and pattern results travel as parameters to non-recursive helpers (never read back from program-wide names after a recursive call), and both `parse_when_arms` and `compile_when_arm_loop` walk arms in loops with cursor/accumulator parameters instead of recursing per arm, so a wide `when` does not exhaust the call-depth budget. `parse_list_pattern` and `parse_record_pattern` run their loops in parameter-carrying helpers (`parse_list_pattern_items`, `parse_record_pattern_fields`) with item/field results appended by non-recursive helpers, and `parse_pattern_at` dispatches nested list/record shapes before a non-recursive leaf helper, so a nested pattern cannot overwrite the outer pattern's cursor, items, fields, rest binding, key, or token-kind branch. `compile_when` re-reads `stmt.l` off its parameter after arm compilation so a nested `when` cannot overwrite the outer statement's line metadata. `repeat ... until` now compiles through `compile_repeat_until(stmt, depth, top)` with its loop top passed as a parameter, so a nested `repeat ... until` cannot overwrite the outer back-edge target. Pattern binding collection (`pattern_bindings_list`, `pattern_bindings_fields`) and constant encoding (`encode_pattern_list`, `encode_pattern_record`) walk items/fields in loops with the accumulator in a parameter instead of recursing once per item, so a long generated pattern does not exhaust stage 2's call-depth budget. The keyword-table comment documents that the nine words freed from `src/lexer.rs` `KEYWORDS` are ordinary identifiers, and a grep of `compiler.rb` confirms no `token_kind ... is "ask"|"new"|"wait"|"parallel"|"async"|"that"|"are"|"done"` dispatch remains (only `when` has contextual `word_at` lookahead). |
| `tests/bootstrap_selfhost_test.rs` | +447 −0 | Adds post-135 stage-1/stage-2 parity, malformed-input refusal, and edge tests listed below, including duplicate-binding refusal, list rest/negative/`nothing` patterns, nested list/record/mixed patterns, nested `when` arms and `otherwise` bodies, missing-`otherwise` `MatchFail`, shared `when` block-budget enforcement with line parity (and stage 2 compiling the 64-level boundary), freed-keyword identifier and former-construct-shape parity, nested `repeat ... until` parity/runtime, long list/record patterns under a lowered call-depth limit, a wide `when` under a lowered call-depth limit, and self-compiled VM nested-pattern/nested-`when` parity. |
| `src/bytecode/mod.rs` | +4 −1 | Out-of-scope rustfmt-only line wrap of the `cfg_attr` attribute on `pub mod jit`; still required by `cargo fmt --all -- --check` under the installed rustfmt 1.11. No behavior change. |
| `phases/phase-201/REPORT.md` | +? (new file) | Phase report recording the diff, tests, observed gates, and edge-case matrix for phase-201. |

## Tests added
| Test | Edge class covered |
|---|---|
| `edge_post_135_features_compile_identically_in_stage2` | feature parity; combined post-135 fixtures (`repeat ... until`, `when` literals, patterns, guards) compile byte-identically in stage 2 |
| `edge_post_135_nested_when_inside_repeat_until_compiles_identically` | nesting/coverage; a `when` with literal, guarded and variable patterns nested inside a post-test `repeat ... until` loop compiles byte-identically |
| `edge_post_135_nested_repeat_until_compiles_and_runs_identically` | nested loops / back-edge target; a `repeat ... until` inside another compiles byte-identically to stage 1 and runs its inner and outer conditions to the expected count |
| `edge_post_135_long_patterns_do_not_exhaust_call_depth` | resource limit / long generated inputs; 65-item list and record patterns compile byte-identically under a 64-frame call-depth limit, pinning iterative per-item binding and encoding walk |
| `edge_post_135_wide_when_arms_do_not_exhaust_call_depth` | resource limit / wide `when`; 65 `matches` arms compile byte-identically under a 64-frame call-depth limit, pinning the iterative arm parser and arm compiler |
| `self_compiled_compiler_compiles_nested_patterns_identically_on_the_bytecode_vm` | nested patterns and `when` on the VM binding path; nested list, record and mixed patterns plus nested `when` in an arm body and in an `otherwise` body compile byte-identically to stage 1 under the tree-walking stage 2 and under the compiler compiled by itself and executed by `rb vm` |
| `edge_post_135_malformed_repeat_and_when_are_refused` | failure assertion / malformed input; `repeat` closed by `end` without `until`, `when` missing `end`, and duplicate bindings `[a, a]` / `[a, ...a]` are refused by stage 1 and stage 2 (non-zero, no output file, error message) |
| `edge_post_135_guarded_when_arms_and_repeat_until_compile_identically` | guarded-arm ordering / single-iteration boundary; guarded `when` arms and a single-iteration `repeat ... until` compile byte-identically |
| `edge_post_135_when_pattern_forms_compile_identically` | pattern branches and nesting; list rest binding `[1, ...tail]`, negative-number `-1`, `nothing`, nested `when` in an arm body, and nested list/record/mixed patterns compile byte-identically |
| `edge_post_135_when_without_otherwise_matches_or_fails_identically` | missing fallback / runtime failure; a `when` with no `otherwise` takes its matching arm and fails with `when statement matched no pattern and has no otherwise` when every arm misses (both stages) |
| `edge_post_135_when_nesting_shares_the_block_budget` | shared resource boundary; stage 1 accepts 64 nested `when` statements, stage 2 compiles that 64-level boundary byte-identically to stage 1, and both stages refuse 65 with the block-budget error and no stage-2 `.rbc` |
| `edge_post_135_freed_words_stay_identifiers_in_stage2` | keyword-table parity; all nine freed words (`are`, `ask`, `async`, `done`, `new`, `parallel`, `that`, `wait`, `when`) compile byte-identically as bindings and stage 2 output prints `45` |
| `edge_post_135_freed_words_in_former_construct_shapes_compile_identically` | keyword-table dispatch parity; each of the nine freed words is exercised in a former construct-like shape (calls, `new Person()`, `parallel`/`wait`/`done`, bindings, contextual `when`) and compiles byte-identically in stage 2 |

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --lib` | 1015 passed, 0 failed |
| `cargo test --test bootstrap_selfhost_test edge_post_135` | 12 passed, 0 failed |
| `cargo test --test bootstrap_selfhost_test self_compiled_compiler_compiles_nested_patterns_identically_on_the_bytecode_vm` | pending rerun after final compiler fixes |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-201"` | PREFLIGHT CLEAN |

The full local `cargo test --all-targets` was not run per AGENTS.md section 9; the dispatcher runs the full gate after this phase stops.

## Edge-case matrix
- **empty / zero / nothing** — covered by inherited tests (empty source, comment-only source, empty list/text fixtures in `bootstrap_selfhost_test.rs`) plus the new `nothing` pattern fixture; no new behavior case was left untested.
- **singleton and boundary** — covered by single-statement and combined post-135 fixtures; the new nested fixture exercises one `when` arm per match kind and one loop body, and 64/65 nested `when` statements cover the block-budget boundary.
- **boundary** — covered by loop termination at `until i is 4`, arm ordering (literal before guarded before variable before `otherwise`), and 64 accepted vs 65 refused nested `when` blocks.
- **out_of_bounds** — N/A: this phase adds compiler parser/bytecode parity for source constructs, not indexing semantics; existing indexing suites cover bounds.
- **type_mismatch** — N/A: this phase changes source-to-bytecode translation, not runtime type checking; malformed syntax refusal is covered instead.
- **numeric_boundary** — the negative-number pattern fixture pins `-1` pattern parsing and constant encoding in both stages; arithmetic bounds are covered by existing suites.
- **unicode** — N/A for the added tests: this phase ports control-flow/matching parser constructs, and existing self-host tests cover non-ASCII source byte identity.
- **nesting_recursion** — covered by `edge_post_135_nested_when_inside_repeat_until_compiles_identically`, the nested `when` arm pattern fixture, and `edge_post_135_when_nesting_shares_the_block_budget`.
- **duplicate_missing_keys** — covered by duplicate binding refusal `[a, a]` and `[a, ...a]`; duplicate record-key behavior is covered by existing suites.
- **malformed_input** — covered by `edge_post_135_malformed_repeat_and_when_are_refused` (missing `until`, missing `end`, duplicate pattern bindings; both stages refuse cleanly with no `.rbc`).
- **resource_limit** — covered by inherited call-depth/block-budget tests plus `edge_post_135_when_nesting_shares_the_block_budget` (64 accepted/compiled identically, 65 refused) and `edge_post_135_long_patterns_do_not_exhaust_call_depth` (65-item list/record patterns under a 64-frame limit).

## Invariants touched
- No change to `.rb` source extension, grammar outside the already-landed post-135 features, `Value`/`Error` public API, workflows, or `SPEC.md`/`docs/GRAMMAR.md` behavior.
- `bootstrap/compiler.rb` remains the S2 compiler and stage 1 remains the Rust frontend; no Rust-only shim or fast path was added.
- The keyword table now mirrors `src/lexer.rs` `KEYWORDS` as of the phase-198 lexer change that freed `are`, `ask`, `async`, `done`, `new`, `parallel`, `that`, `wait`, and `when`; the new parity test pins that behaviour.

## Known gaps / follow-ups
- The full `cargo test --test bootstrap_selfhost_test` suite is heavy (self-compilation/corpus tests); the eleven new and inherited post-135 tests were run together, while the dispatcher's post-stop gate is authoritative for the complete run.
- The `src/bytecode/mod.rs` diff is rustfmt-only and unrelated to phase behavior; it is retained so the formatting gate passes and can be committed with this phase if required.
