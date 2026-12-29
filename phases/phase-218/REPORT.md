# Phase 218 — Fix v0.58.2 module resolution and visibility regression (F-NIGHTLY-01)

## What changed
| File | Lines | What |
|---|---|---|
| src/interpreter.rs | +73 −26 | Orders module search candidates `modules/<name>.rbl`, `src/<name>.rbl`, then `.redblue` and `.rb` candidates so `.rbl` outranks a path stub and a package's `src/` fallback is reached; runs module-file declarations in source order through `runtime::module_bindings`; attaches the module's hidden variables and a sibling scope holding every function (private and unlisted included) to every module-file function before export filtering, mirroring `publish_module_functions`, and attaches module-function siblings to declared-module exports. |
| src/bytecode/vm.rs | +2 −2 | Applies the same `.rbl`-before-`.rb` and `src/` ordering in `module_paths` so the default bytecode VM agrees with the tree-walker and analyzer. |
| src/bundle.rs | +3 −0 | Adds `src/<name>.rbl`, `src/<name>.redblue`, and `src/<name>.rb` to `Bundler::resolve` in the same precedence order as the VMs. |
| src/project.rs | +136 −9 | Keeps `find_project_root` manifest-only (`redblue.manifest`), gives `find_test_root` the marker-aware walk requiring a regular `rb.toml` with a `[package]` section or a regular `package.json` beside Redblue `.rbl`/`.redblue`/`.rb` source under `src/`, plus a `src/`/`tests/` layout, and keeps `check_project_root` validating a same-directory manifest while accepting a valid marker-only test root. |
| src/lib.rs | +64 −5 | Bare `rb test` resolves through `find_test_root` and validates the root through `check_project_root`; adds an updater-dispatch test proving a marker-only directory keeps bare `rb update` on the self-updater path. |
| src/package.rs | +64 −1 | Extracts `project_root_in` for `current_project_root` (manifest-only discovery) and tests that a marker-only directory without `redblue.manifest` is refused. |
| src/testing/harness.rs | +1 −1 | Uses `find_test_root` so `rb test tests/<file>` from a package rooted by `rb.toml`/`package.json` resolves imports against the package root rather than `tests/`. |
| src/runtime.rs | +24 −12 | Adds `ModuleLoader::declare_function` and runs top-level function declarations in source order inside `module_bindings`, sharing the variable-binding path with the tree-walking loader. |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | +6 −0 | Adds `F-NIGHTLY-01` under Nightly Sweep Module Resolution & Visibility Regressions with status `[RESOLVED by phase-218]` and root-cause/repro details. |
| tests/phase_218_module_resolution_visibility_test.rs | new (943) | Adds 26 dual-engine regression tests covering `.rbl` vs `.rb`/`.redblue` stubs, package `src/` fallback (`.rbl`, `.rb`, `.redblue`), bundling `src/` modules and cross-candidate bundler precedence (`.rbl`, `.rb`, `.redblue`), sibling/later private helpers including explicit-export chained unlisted helpers, module top-level order, package-root discovery/precedence and non-regular marker refusal, unrelated JS `package.json` + `src/` not shadowing an enclosing manifest, bare `rb test`, package command refusal without a manifest, and clean missing-module failure. |

## Tests added
| Test | Edge class covered |
|---|---|
| `edge_rbl_module_outranks_rb_path_stub_on_both_engines` | Precedence: `src/<name>.rbl` beats a `modules/<name>.rb` stub, and `modules/<name>.rbl` beats both on Bytecode VM and interpreter. |
| `edge_package_src_module_resolves_for_explicit_test_file_on_both_engines` | Package root fallback with `rb.toml` and `package.json` markers; explicit test-file harness run on both engines. |
| `edge_bundler_embeds_src_module_when_modules_is_absent` | Bundler emits a runnable artifact for a `src/<name>.rbl` module with no `modules/` directory; both engines run it after `src/` is removed and must return the computed value `8`. |
| `edge_module_functions_reach_later_sibling_helpers_on_both_engines` | Module file function calls a helper declared later; chained sibling calls work. Failure assertion: unlisted helper is refused with `Module 'Tool' has no function 'helper'`. |
| `edge_declared_module_functions_reach_later_private_helpers_on_both_engines` | Declared module's exported function reaches a later `private` sibling helper on both engines. |
| `edge_module_top_level_set_can_call_declared_helper_on_both_engines` | Module top-level `set` executes in source order and calls a helper declared before it on both engines. |
| `edge_missing_module_is_refused_cleanly_on_both_engines` | Failure assertion: missing import returns clean `Cannot find module` runtime error on both engines. |
| `edge_src_rbl_module_outranks_src_rb_sibling_on_both_engines` | Precedence: `src/<name>.rbl` outranks a `src/<name>.rb` sibling on both engines. |
| `edge_modules_redblue_is_outranked_by_src_rbl` | Precedence: newly reversed order, `src/<name>.rbl` now outranks a `modules/<name>.redblue` copy on both engines. |
| `edge_module_resolves_from_src_rb_on_both_engines` | New candidate: a module located only at `src/<name>.rb` resolves on both engines. |
| `edge_module_resolves_from_src_redblue_on_both_engines` | New candidate: a module located only at `src/<name>.redblue` resolves on both engines. |
| `edge_bundler_embeds_src_rb_module_when_modules_is_absent` | New bundler candidate: emits a runnable artifact for a `src/<name>.rb` module with no `modules/` directory; both engines return `22` after `src/` is removed. |
| `edge_private_helper_in_declared_module_is_not_exported` | Visibility/failure: a `private` helper is refused through the module alias with a named error. |
| `edge_missing_module_import_is_an_error_on_both_engines` | Failure assertion: missing import is an error on both engines (`assert!(result.is_err())`). |
| `edge_explicit_export_unlisted_helper_reaches_later_unlisted_sibling_on_both_engines` | Explicit `export entry` calls an unlisted helper that calls a later-declared unlisted sibling and hidden variable; both engines return `105`, and the unlisted helper stays refused through the alias. |
| `edge_test_root_ignores_intermediate_unrelated_package_marker` | Intermediate bare `package.json`/`rb.toml` directories with no `src/`/`tests/` layout are ignored by both root finders and by harness module resolution to the enclosing manifest. |
| `edge_unrelated_js_package_with_src_does_not_shadow_enclosing_manifest` | An unrelated JavaScript `package.json` beside `src/` (TypeScript/JS files, including nested sources) is not a Redblue package root; both root finders and harness resolution keep the enclosing manifest. |
| `edge_nested_package_marker_root_beats_enclosing_manifest` | Nested `rb.toml` and `package.json` package roots win over an enclosing `redblue.manifest` for `find_test_root`, while manifest-only `find_project_root` keeps the enclosing manifest. |
| `edge_same_directory_manifest_takes_precedence_over_package_marker` | A malformed `redblue.manifest` beside `package.json` is still validated and refused by `check_project_root`; manifest precedence is explicit. |
| `edge_find_project_root_and_bare_rb_test_resolve_package_marker_root` | Both markers resolve through `find_test_root` while `find_project_root` stays manifest-only, and bare `rb test` in that package root runs the imported-`src` test green without any `redblue.manifest`. |
| `edge_bundler_embeds_src_redblue_module_when_modules_is_absent` | New bundler candidate: emits a runnable artifact for a `src/<name>.redblue` module with no `modules/` directory; both engines return `32` after `src/` is removed. |
| `edge_package_marker_that_is_not_a_regular_file_is_refused` | Refusal: a directory or dangling symlink named `rb.toml`/`package.json` is not a package marker, `find_test_root` rejects it, `check_project_root` refuses it, and bare `rb test` exits non-zero with `No Redblue project found`. |
| `edge_package_command_refuses_marker_only_directory_without_manifest` | `rb add` in a marker-only directory without `redblue.manifest` fails naming `redblue.manifest is required`. |
| `edge_bundler_prefers_src_rbl_over_modules_rb_stub` | Bundler precedence matches both engines: `src/<name>.rbl` outranks a `modules/<name>.rb` stub in the bundled artifact after sources are removed. |
| `edge_bundler_prefers_src_rbl_over_modules_redblue` | Bundler precedence matches both engines: `src/<name>.rbl` outranks `modules/<name>.redblue` in the bundled artifact after sources are removed. |
| `edge_bundler_prefers_modules_rbl_over_src_rbl` | Bundler precedence matches both engines: `modules/<name>.rbl` outranks `src/<name>.rbl` in the bundled artifact after sources are removed. |

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test` (full suite) | deferred to dispatcher gate; not run locally per speed discipline |
| `cargo test --lib` | 1141 tests, 0 failed, 0 ignored |
| `cargo test --test phase_218_module_resolution_visibility_test` | 26 tests, 0 failed, 0 ignored |
| `cargo test --test discovery_test --test bundle_test --test package_cli_test --test upgrade_test` | all four targets green, 0 failed, 0 ignored |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-218"` | pass |

## Invariants touched
- Module resolution now consistently prefers `.rbl` over `.rb` (and `modules/<name>.rbl` over `src/<name>.rbl`) across both VMs, analyzer lookup, and bundler.
- Explicit export lists and `private` visibility remain enforced: unlisted/private helpers are callable only from inside the module, never through the module alias.
- No grammar, `.rb` extension, `Value` representation, or test-gating weakening changes.

## Known gaps / follow-ups
- Full `cargo test --all-targets` and heavy differential/bootstrap suites remain CI-only per local speed discipline; all touched targets and the complete `--lib` suite were run locally.
- `find_project_root` remains manifest-only so package commands and the `rb update` switch only treat a directory as a Redblue project when `redblue.manifest` is present; `find_test_root` recognizes regular package markers beside `src/`/`tests/` for bare `rb test` and explicit test files.
