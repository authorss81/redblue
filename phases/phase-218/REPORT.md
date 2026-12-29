# Phase 218 — Fix v0.58.2 module resolution and visibility regression (F-NIGHTLY-01)

## What changed
| File | Lines | What |
|---|---|---|
| src/interpreter.rs | +121 −26 | Orders module search candidates `modules/<name>.rbl`, `src/<name>.rbl`, then `.redblue` and `.rb` candidates so `.rbl` outranks a path stub and a package's `src/` fallback is reached; runs module-file declarations in source order through `runtime::module_bindings`; carries the module's full binding scope (hidden variables and every sibling function) on each module function through `FunctionValue::module_scope`, so functions declared before a later `set` still read that binding and returned helpers/callbacks keep later-declared and unlisted siblings after the caller frame is gone; caches the expanded runtime module scope per VM so calls reuse it instead of rebuilding it, and preserves an already-attached inner module scope for nested modules. Adds module member property reads (`Module.member`) by resolving exported qualified members through the module alias while preserving ordinary record/object property access and private-member refusal. |
| src/bytecode/vm.rs | +104 −64 | Applies the same `.rbl`-before-`.rb` and `src/` ordering in `module_paths`; attaches the module's full binding scope to file-module and declared-module functions instead of a one-level sibling snapshot so the default bytecode VM agrees with the tree-walker for later `set` bindings, returned values, nested modules and callbacks; caches the expanded runtime module scope per VM like the interpreter; resolves module member property reads through a marked `LOAD` receiver and temporary module-namespace value so `Module.member` matches the tree-walking VM, including private-member refusal and missing-member `nothing`. |
| src/value.rs | +250 −5 | Adds `FunctionValue::module_scope` (shared `Arc<CapturedScope>` of raw module bindings, avoiding a reference cycle), `attach_module_scope`, and `module_runtime_scope`; makes `CapturedScope` an `Arc`-backed copy-on-write map so runtime module scope pushes are cheap clones while `set` still detaches a local copy from a captured snapshot; compares module scopes by `Arc` identity (`same_module_scope`) and integrates the field with structural equality, cycle teardown/clearing/visit helpers, and cache resetting. |
| src/bundle.rs | +3 −0 | Adds `src/<name>.rbl`, `src/<name>.redblue`, and `src/<name>.rb` to `Bundler::resolve` in the same precedence order as the VMs. |
| src/project.rs | +149 −9 | Keeps `find_project_root` manifest-only (`redblue.manifest`), gives `find_test_root` the marker-aware walk requiring a regular `rb.toml` with a `[package]` section (ignoring trailing comments, refusing non-UTF-8 without panicking) or a regular `package.json` beside Redblue `.rbl`/`.redblue` source under `src/` (bare Ruby `.rb` is rejected), plus a `src/`/`tests/` layout, and keeps `check_project_root` validating a same-directory manifest while accepting a valid marker-only test root. |
| src/lib.rs | +82 −5 | Bare `rb test` resolves through `find_test_root` and validates the root through `check_project_root`; keeps the updater-dispatch fixture inside a unique `temp_dir()` subdirectory with a cleanup guard and asserts a marker-only directory never becomes its own manifest root. |
| src/package.rs | +79 −1 | Extracts `project_root_in` for `current_project_root` (manifest-only discovery) and tests that a marker-only directory without `redblue.manifest` is refused, using a unique `temp_dir()` fixture with a cleanup guard and assertions that tolerate only an enclosing ancestor manifest. |
| src/testing/harness.rs | +1 −1 | Uses `find_test_root` so `rb test tests/<file>` from a package rooted by `rb.toml`/`package.json` resolves imports against the package root rather than `tests/`. |
| src/runtime.rs | +64 −13 | Adds `ModuleLoader::declare_function` and runs top-level function declarations in source order inside `module_bindings`, sharing the variable-binding path with the tree-walking loader; hashes a function's module scope by its scope handle length instead of walking every binding, matching handle-identity equality, and adds a unit test for equality/hash consistency. |
| src/channel.rs | +12 −0 | Includes a function's module scope in channel buffer memory accounting. |
| src/repl/weight.rs | +10 −1 | Includes a function's module scope in `.mem` weight accounting. |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | +6 −0 | Adds `F-NIGHTLY-01` under Nightly Sweep Module Resolution & Visibility Regressions with status `[RESOLVED by phase-218]` and root-cause/repro details. |
| src/bytecode/codegen.rs | +16 −3 | Lowers a property read on a variable receiver to a flagged `LOAD` followed by `LOAD_PROPERTY`, so module namespaces reach the VM without changing ordinary value loads. |
| src/bytecode/opcode.rs | +10 −0 | Adds `MODULE_PROPERTY_RECEIVER_LOAD` as an `Opcode::Load` aux flag so `Module.member` property reads are distinguishable without changing any opcode byte. |
| src/bytecode/mod.rs | +1 −0 | Re-exports `MODULE_PROPERTY_RECEIVER_LOAD` to codegen and the bytecode VM. |
| tests/bytecode_vm_test.rs | +2 −2 | Asserts a declared module's exported `set` now prints its published value (`Geometry.scale` → `2`) on both engines after property reads were implemented. |
| tests/phase_218_module_resolution_visibility_test.rs | new (1584) | Adds 46 dual-engine regression tests covering `.rbl` vs `.rb`/`.redblue` stubs, `src/<name>.redblue` vs `modules/<name>.rb`, package `src/` fallback, bundling and cross-candidate bundler precedence, sibling/later private helpers (including returned helpers and callbacks after the caller frame is gone), declared-module later hidden `set` visibility, nested declared modules keeping their inner scope, module-function scope identity equality/hash consistency, list-held literal scope limitation, module top-level order, package-root discovery/precedence (including `[package] # comment`, non-UTF-8 `rb.toml`, and Ruby `.rb` beside `package.json`), non-regular marker refusal, bare `rb test`, package command refusal without a manifest, and clean missing-module failure. |
| tests/phase_153_cycle_collector_test.rs, tests/phase_155_intrusive_rc_test.rs | +1 −1 each | Converts hand-built `IndexMap` capture scopes through `CapturedScope::from` for the `Arc`-backed scope type; no assertions changed. |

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
| `edge_returned_module_helper_keeps_sibling_scope_on_both_engines` | A published module entry returns an unlisted helper; both engines call it after the entry frame is gone and pass it as a `map` callback, reaching a later unlisted sibling and hidden variable (`105` / `102103`). |
| `edge_src_redblue_module_outranks_modules_rb_stub_for_engines_and_bundler` | Precedence: `src/<name>.redblue` outranks a `modules/<name>.rb` stub on both engines and in the bundled artifact after sources are removed. |
| `edge_package_json_beside_ruby_rb_source_is_not_a_package_root` | A `package.json` beside Ruby `.rb` files under `src/` is ignored by both root finders; the enclosing manifest remains the root. |
| `edge_rb_toml_package_header_with_trailing_comment_is_accepted` | An `rb.toml` `[package]` header followed by a trailing `#` comment is recognized as a package marker and passes `check_project_root`. |
| `edge_rb_toml_non_utf8_marker_is_refused_without_panicking` | An `rb.toml` containing non-UTF-8 bytes is refused as a package marker without panicking and does not become a package root. |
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
| `edge_nested_declared_module_keeps_inner_scope_when_reexported_on_both_engines` | Nested declared module: an exported outer variable holds an inner module function whose body calls a later inner sibling; both engines keep the inner scope instead of overwriting it with the outer module's helper (`7007`). |
| `edge_declared_module_function_reads_later_hidden_set_on_both_engines` | Declared module: an exported function declared before a later `set hidden to 7` reads that hidden non-function binding on both engines, matching file-module behavior. |
| `edge_module_function_scope_equality_matches_scope_identity` | Scope identity equality: two module functions sharing one scope handle compare equal, while a distinct scope with reversed insertion order and an unattached function compare unequal. |
| `edge_module_function_groupby_hash_agrees_with_equality_on_both_engines` | Equality/hash consistency: two returned references to the same module function land in one `groupby` group on both engines. |
| `edge_module_list_held_function_literal_gains_module_scope_on_both_engines` | A function literal held in a declared module's list keeps the module scope after the module frame is gone and reaches a later sibling (`5`). |
| `edge_module_container_held_declared_helper_reaches_later_sibling_on_both_engines` | List-, record-, nested-container- and exported-module-property-held declared helpers keep the module scope and reach later siblings and hidden variables (`105105`, `105`, `7`). |
| `edge_rb_toml_bom_package_header_is_accepted` | A UTF-8 BOM before an `rb.toml` `[package]` header is accepted as a package marker. |
| `edge_rb_toml_multiline_string_package_is_not_a_marker` | A `[package]` sequence inside a multiline TOML string is not treated as a package marker. |
| `edge_package_json_with_only_tests_source_is_a_package_root` | A `package.json` beside a `tests/` tree is recognized as a package root. |
| `edge_deeply_nested_src_tree_is_bounded_and_falls_back_cleanly` | Very deep `src/` nesting is bounded and falls back cleanly instead of overflowing or misrooting. |
| `edge_package_json_beside_symlinked_rbl_source_is_a_package_root` | A `package.json` beside a symlinked `.rbl` source under `src/` is still a valid package root. |
| `edge_declared_module_property_reads_exported_value_through_alias_on_both_engines` | Declared-module exported list is readable as `Alias.items[0]` through an import alias and combines with an aliased module call (`37`). |
| `edge_declared_module_property_missing_member_answers_nothing_on_both_engines` | A property read of an unpublished declared-module member answers `nothing` on both engines. |
| `edge_module_file_property_refuses_private_member_through_alias_on_both_engines` | Failure assertion: reading a private module-file member as a property through an alias fails with `Module 'Secret' member 'hidden' is private` on both engines. |
| `edge_declared_module_property_does_not_shadow_bound_record_on_both_engines` | An ordinary record bound under a module name wins over module namespace lookup when reading a property (`9`). |
| `runtime::module_scope_hash_tests::edge_module_scope_equality_and_hash_are_consistent` | Unit equality/hash check: clones sharing a module scope compare equal and hash equally, while a distinct equal-looking scope and an unattached function are unequal. |

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test` (full suite) | deferred to dispatcher gate; not run locally per speed discipline |
| `cargo test --lib` | 1142 passed, 0 failed, 0 ignored |
| `cargo test --test phase_218_module_resolution_visibility_test` | 46 passed, 0 failed, 0 ignored |
| `cargo test --test module_system_test --test bytecode_vm_test --test phase_218_module_resolution_visibility_test` | 84 + 86 + 46 passed, 0 failed, 0 ignored |
| `cargo test --test discovery_test --test bundle_test --test package_cli_test --test upgrade_test --test module_system_test` | all five targets green, 0 failed, 0 ignored |
| `cargo test --test phase_153_cycle_collector_test --test phase_155_intrusive_rc_test --test phase_158_purple_roots_test --test phase_178_structural_equality_test --test module_system_test --test closure_capture_test --test function_literal_test --test phase_218_module_resolution_visibility_test` | all eight targets green, 0 failed, 0 ignored |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-218"` | pass |

## Invariants touched
- Module resolution now consistently prefers `.rbl` over `.rb` (and `modules/<name>.rbl` over `src/<name>.rbl`) across both VMs, analyzer lookup, and bundler.
- Explicit export lists and `private` visibility remain enforced: unlisted/private helpers are callable only from inside the module, never through the module alias.
- No grammar, `.rb` extension, `Value` representation, or test-gating weakening changes.

## Known gaps / follow-ups
- Full `cargo test --all-targets` and heavy differential/bootstrap suites remain CI-only per local speed discipline; all touched targets and the complete `--lib` suite were run locally.
- `find_project_root` remains manifest-only so package commands and the `rb update` switch only treat a directory as a Redblue project when `redblue.manifest` is present; `find_test_root` recognizes regular package markers beside `src/`/`tests/` for bare `rb test` and explicit test files.
