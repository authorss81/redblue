# Phase 218 — Fix v0.58.2 module resolution and visibility regression (F-NIGHTLY-01)

## What changed
| File | Lines | What |
|---|---|---|
| src/interpreter.rs | +48 −26 | Orders module search candidates `modules/<name>.rbl`, `src/<name>.rbl`, then `.redblue` and `.rb` candidates so `.rbl` outranks a path stub and a package's `src/` fallback is reached; runs module-file declarations in source order through `runtime::module_bindings`; attaches the finished module scope to module-file functions and module-function siblings to declared-module exports so later/private helpers resolve on the tree-walking engine. |
| src/bytecode/vm.rs | +2 −2 | Applies the same `.rbl`-before-`.rb` and `src/` ordering in `module_paths` so the default bytecode VM agrees with the tree-walker and analyzer. |
| src/bundle.rs | +3 −0 | Adds `src/<name>.rbl`, `src/<name>.redblue`, and `src/<name>.rb` to `Bundler::resolve` in the same precedence order as the VMs. |
| src/project.rs | +33 −1 | Adds `find_test_root`/`walk_up` recognizing `redblue.manifest`, `rb.toml`, or `package.json` as a test root; preserves existing `find_project_root` nearest-manifest behavior. |
| src/testing/harness.rs | +1 −1 | Uses `find_test_root` so `rb test tests/<file>` from a package rooted by `rb.toml`/`package.json` resolves imports against the package root rather than `tests/`. |
| src/runtime.rs | +24 −12 | Adds `ModuleLoader::declare_function` and runs top-level function declarations in source order inside `module_bindings`, sharing the variable-binding path with the tree-walking loader. |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | +6 −0 | Adds `F-NIGHTLY-01` under Nightly Sweep Module Resolution & Visibility Regressions with status `[RESOLVED by phase-218]` and root-cause/repro details. |
| tests/phase_218_module_resolution_visibility_test.rs | new (406) | Adds 14 dual-engine regression tests covering `.rbl` vs `.rb`/`.redblue` stubs, package `src/` fallback (`.rbl`, `.rb`, `.redblue`), bundling `src/` modules (`.rbl` and `.rb`), sibling/later private helpers, module top-level order, and clean missing-module failure. |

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

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test` | 3251 passed, 0 failed |
| `cargo test --lib` | 1139 passed, 0 failed, 0 ignored |
| `cargo test --test phase_218_module_resolution_visibility_test` | 14 passed, 0 failed, 0 ignored |
| `cargo test --test phase_088_scanner_test` | 9 passed, 0 failed, 0 ignored |
| `cargo test --test module_system_test` | 84 passed, 0 failed, 0 ignored |
| `cargo test --test bundle_test` | 41 passed, 0 failed, 0 ignored |
| `cargo test --test phase_213_default_engine_test` | 27 passed, 0 failed, 0 ignored |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-218"` | pass |

## Invariants touched
- Module resolution now consistently prefers `.rbl` over `.rb` (and `modules/<name>.rbl` over `src/<name>.rbl`) across both VMs, analyzer lookup, and bundler.
- Explicit export lists and `private` visibility remain enforced: unlisted/private helpers are callable only from inside the module, never through the module alias.
- No grammar, `.rb` extension, `Value` representation, or test-gating weakening changes.

## Known gaps / follow-ups
- Full `cargo test --all-targets` and heavy differential/bootstrap suites remain CI-only per local speed discipline; all touched targets and the complete `--lib` suite were run locally.
- Bare `rb test` project discovery still walks for `redblue.manifest`; explicit test-file runs (`rb test tests/<file>`) now recognize package roots marked by `rb.toml`/`package.json`, which is the package sweep path fixed here.
