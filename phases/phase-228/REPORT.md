# Phase 228 — Fix modules with 2+ export statements losing earlier exported functions (F-NIGHTLY-02)

## What changed
| File | Lines | What |
|---|---|---|
| src/parser.rs | +31 −16 | `module_exports` now accumulates (`export all` widens the surface) and deduplicates names across every `export` statement in a module body instead of keeping only the last statement; docs updated to match. |
| src/lsp.rs | +15 −5 | LSP module export tracking accumulates names and ORs `all` across statements, matching `parser::module_exports`. |
| src/bytecode/codegen.rs | +37 −22 | Compiler validates every explicit export name even alongside `export all`, publishes the full non-private surface for `all`, and still carries `NO_CONST` for an explicit missing name so the VM refuses it at runtime. |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | +1 −0 | Logs and resolves F-NIGHTLY-02 (phase-228) with the repro and fix. |
| tests/phase_228_multiple_exports_test.rs | +460 −0 | Both-engine, analyzer, LSP, and bundler coverage for accumulated exports, first/last visibility, `export all` before and after explicit exports, refusal of unexported/private/object declarations, duplicate exports, and per-statement validation. |

## Tests added
| Test | Edge class covered |
|---|---|
| `edge_file_module_multiple_exports_publish_first_and_last` | boundary: file module with 2, 10, and 65 separate `export` statements exposes first and last on both VMs |
| `edge_declared_module_multiple_exports_publish_first_and_last` | boundary: declared `module ... end` with 2, 10, and 65 separate `export` statements exposes first and last on both VMs |
| `multiple_exports_still_refuse_unexported_helper` | failure assertion: unexported helper in file and declared modules with 2+ exports refused with `Module '<name>' has no function '<private>'` |
| `edge_multiple_exports_bind_variables_for_the_analyzer` | analyzer + both VMs: variables named by separate export statements remain visible to importers |
| `edge_multiple_exports_export_all_widens_surface` | singleton/combination: `export all` alongside an explicit export publishes the whole public surface |
| `multiple_exports_validate_every_statement` | duplicate_missing_keys / failure assertion: rejected exports from earlier statements (missing and private) still fail; duplicate exports publish once |
| `edge_multiple_exports_export_all_before_explicit_widens_surface` | ordering: `export all` followed by an explicit `export` keeps the full public surface on both engines, file and declared modules |
| `multiple_exports_export_all_still_validates_explicit_names` | failure assertion: explicit private and missing names after `export all` are still refused by the walker, both engines, and the compiler |
| `edge_lsp_accumulates_multiple_export_statements` | LSP: `export all` before explicit export and separate explicit exports both keep every published member visible to completion |
| `edge_bundle_preserves_multiple_exports` | bundler: bundled module with multiple export statements runs on both VMs after sibling modules are removed |

## Edge-case matrix
- empty — covered by existing `edge_empty_visibility_module_exports_no_members` and module-with-no-export tests in `tests/module_system_test.rs` (still green); no new empty-input path added.
- singleton — covered by existing single-export tests in `tests/module_system_test.rs` and by `export all` alongside one explicit export in `edge_multiple_exports_export_all_widens_surface`.
- boundary — covered: 2, 10, and 65 separate `export` statements on file and declared modules (first and last members).
- out_of_bounds — N/A: the change is list accumulation over parsed statements; there is no index or numeric bound behaviour.
- type_mismatch — N/A: export names are identifiers validated by the parser/validator; no new typed value path.
- numeric_boundary — N/A: no arithmetic or numeric parsing changed.
- unicode — N/A: identifier lexing and module names are unchanged; export accumulation treats names as opaque strings.
- nesting_recursion — N/A: export statements live at module-body top level; the change does not add recursion.
- duplicate_missing_keys — covered: `multiple_exports_validate_every_statement` asserts duplicate names publish once and earlier missing/private names are still refused.
- malformed_input — covered by existing malformed `export` parser refusals in `tests/module_system_test.rs` (still green); parser grammar unchanged.
- resource_limit — N/A: accumulation is bounded by the module's own AST statements; 65-export test exercises the stated scale.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1167 passed, 0 failed |
| cargo test --test phase_228_multiple_exports_test | 10 passed, 0 failed |
| cargo test --test module_system_test --test bundle_test --test phase_218_module_resolution_visibility_test --test phase_226_module_resolution_edge_test --test parser_hardening_test | 240 passed, 0 failed (84+41+66+20+29) |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-228" | pass (PREFLIGHT CLEAN, exit 0) |

## Invariants touched
- None: no syntax, `Value`, `Error`, or `.rb` extension changes. Modules still publish only their declared exports; unexported and private helpers remain refused, and explicit `export all` semantics are unchanged. Multiple `export` statements now union their names instead of discarding all but the last.

## Known gaps / follow-ups
- None.
