# Phase 226 — Fix remaining F-NIGHTLY-01 edge cases (declared module in .rbl file & app PascalCase lookup)

## What changed
| File | Lines | What |
|---|---|---|
| src/parser.rs | +22 −0 | `module_body_named` selects the declared module matching the imported name after leading imports or sibling modules |
| src/runtime.rs | +176 −7 | shared ordered module search candidates (including extensionless snake_case fallback); bidirectional snake_case matching; multi-module-only refusal; `module_bindings_named` binds the selected declaration |
| src/interpreter.rs | +32 −28 | shared module search candidates; resolved named module body selection for analyzer/runtime/private/member lookups; analyzer-facing published-name union for a mismatched multi-module file so the refusal stays catchable |
| src/bytecode/vm.rs | +12 −21 | shared module search candidates; resolved named module body selection for module loading/private/member lookups |
| src/bundle.rs | +283 −87 | shared module search candidates; snake_case declaration acceptance and emission under the import name; single-module name-mismatch fallback; bundling a declared module after leading imports |
| src/analyzer.rs | +5 −1 | module effect resolution refuses mismatched multi-module files before reading a fallback body, leaving the shared refusal to the runtime |
| src/project.rs | +22 −17 | `find_test_root` accepts `rb.toml` with top-level `[app]` as well as `[package]`; matching doc contract |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | +1 −1 | F-NIGHTLY-01 remaining cases resolved by phase-226 |
| tests/phase_226_module_resolution_edge_test.rs | +714 −0 | New analyzed both-engine, runtime-only, and bundler regression tests |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_imported_file_with_leading_import_and_matching_module_exposes_exports | leading imports / multiple module declarations / selection |
| edge_bundler_inlines_declared_module_after_leading_import | leading imports / bundler inline |
| edge_app_toml_and_manifest_are_recognized_test_roots | `[app]` package root / redblue.manifest root / test harness both engines |
| edge_pascal_case_import_falls_back_to_snake_case_module_on_both_engines | exact-case precedence / PascalCase-to-snake_case fallback |
| edge_pascal_case_import_snake_file_with_two_modules_binds_selected_module | snake_case fallback / sibling modules / selected declaration bindings |
| edge_bundler_inlines_snake_case_module_for_pascal_case_import | bundler PascalCase import / snake_case declaration |
| edge_bundler_inlines_selected_module_from_multi_module_file | bundler multi-module file / matching declaration selection |
| edge_bundler_drops_unselected_siblings_and_top_level_imports | unselected sibling declarations / top-level imports omitted from bundle |
| edge_exact_case_root_file_wins_over_snake_case_fallback_everywhere | shared search precedence across both engines and bundler |
| edge_missing_module_and_private_helper_fail_cleanly_on_both_engines | missing module failure / unlisted private helper failure |
| edge_exact_case_declaration_wins_over_snake_case_declaration_in_same_file | exact-case declaration precedence in same file |
| edge_acronym_import_falls_back_to_snake_case_file | acronym prefix PascalCase-to-snake_case fallback |
| edge_digit_import_falls_back_to_snake_case_file | digit suffix PascalCase-to-snake_case fallback |
| edge_mismatched_multi_module_file_is_refused_by_engines_and_bundler | mismatched multi-module declaration refusal on both engines and bundler, analyzer acceptance, catchable runtime refusal |
| edge_single_module_with_different_declared_name_is_still_accepted | single-module name-mismatch backward compatibility on both engines, analyzer, and bundler |
| edge_snake_case_import_selects_pascal_case_declaration_in_multi_module_file | snake_case import to PascalCase declaration selection on both engines, analyzer, and bundler |
| edge_extensionless_snake_case_module_falls_back_for_pascal_case_import | extensionless snake_case fallback path for PascalCase imports |

## Required edge-case matrix
- empty — N/A: module lookup and marker detection have no empty-collection input.
- singleton — covered by exact-case module winning over snake_case fallback and single-module files.
- boundary — covered by matching module selected among multiple declarations after leading imports.
- out_of_bounds — N/A: no indexing/range operation changed.
- type_mismatch — N/A: no value type coercion changed.
- numeric_boundary — N/A: no arithmetic or numeric parsing changed.
- unicode — N/A: module names are identifiers; existing lexer validation applies.
- nesting_recursion — N/A: module path lookup stays flat; no recursion added.
- duplicate_missing_keys — covered by missing `MissingThing` module error and private/unlisted helper refusal.
- malformed_input — covered by existing non-UTF-8 and marker tests in phase-218 suite; unchanged.
- resource_limit — N/A: no unbounded scan or new resource path added.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | pass (1162 passed, 0 failed) |
| cargo test --test phase_226_module_resolution_edge_test | pass (17 passed, 0 failed) |
| cargo test --test phase_218_module_resolution_visibility_test | pass (66 passed, 0 failed) |
| cargo test --test bundle_test | pass (41 passed, 0 failed) |
| cargo test --test module_system_test | pass (84 passed, 0 failed) |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-226 | pass (PREFLIGHT CLEAN) |

## Invariants touched
- None of the language surface invariants changed; existing syntax and extension rules are preserved.

## Known gaps / follow-ups
- None.
