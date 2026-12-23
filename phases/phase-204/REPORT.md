# Phase 204 — Add the Package Lifecycle CLI (`rb install`, `rb add`, `rb remove`, `rb update`, `rb search`, `rb tree`, `rb publish`)

## What changed
| File | Lines | What |
|---|---|---|
| src/package.rs | new | Implements the package lifecycle commands (`install`, `add`, `remove`, `update`, `search`, `tree`, `publish` and `pkg` aliases): manifest parsing/rendering, project/registry discovery, deterministic resolution against a local `DirRegistry`, lock-pin preservation for non-update commands (including transitive pins via `PinnedRegistry`), content-addressed cache validation/hydration before any project module copy, idempotent lock/manifest writes, named errors for every refusal, and an explicit refusal for a declared dependency missing from the resolution instead of silently omitting its tree line. Manifest edits append or delete only the affected `dependency` line, preserving comments, blank lines, line endings and the author's ordering. `rb remove` drops the dependency before resolving and validates only still-present locked modules against the old lock, so broken/missing removed modules cannot trap the user. Lock, manifest and hydrated project module writes are backed up and rolled back together if a later write fails. `rb tree` tracks fully rendered modules so shared diamond subgraphs print `(already shown)` once instead of expanding exponentially. |
| src/lib.rs | +144 −1 | Declares `package`, dispatches the package subcommands before the legacy argument-count switch, keeps `rb update` on the self-updater alias path outside a project and for `--check`/`--version`/`--help`/unknown flags (routing to the package updater only with package flags or inside a project), and lists the package subcommands while documenting `rb update` as the `rb upgrade` alias. |
| src/manifest.rs | +1 −1 | Exposes the existing `check_lockfile` helper as `pub(crate)` so `rb add` refuses to re-bless a tampered locked module before rewriting the lock. |
| tests/package_cli_test.rs | new | 22 integration tests driving the real `rb` binary against scratch projects under `target/tmp/package-cli-test/`, covering the full lifecycle, comment-preserving manifest edits, manifest-only version cache separation, lock-pin preservation, external-registry cache tampering, and the required edge cases. |
| tests/upgrade_test.rs | +19 | Adds a non-vacuous assertion that `rb update --bogus` reaches the self-updater argument parser (`rb upgrade does not take '--bogus'`), not the package parser or a missing-project error. |

## Tests added
| Test | Edge class covered |
|---|---|
| install_unknown_package_is_a_named_error_not_the_usage_banner | failure assertion / missing package produces a named error, not the usage banner |
| add_and_remove_rewrite_manifest_and_lock_deterministically_and_hydrate_cache | add/remove manifest+lock rewrite, cache hydration, byte-identical second run (idempotence), runtime import through the lock |
| edge_add_and_remove_preserve_manifest_comments_blank_lines_and_order | comment/blank-line/order preservation: add appends only its dependency line and remove deletes only the removed line |
| edge_publish_versions_with_identical_source_and_different_manifests_cache_separately | content-address boundary: two versions with identical source and differing manifests keep distinct cache entries and both install |
| edge_empty_manifest_supports_install_update_tree_and_pkg_aliases | empty manifest / empty tree root, install/update/tree/remove and `rb pkg` aliases |
| edge_missing_registry_is_a_named_error | missing registry directory (add/tree/search) |
| edge_duplicate_dependency_is_refused | conflicting duplicate add and duplicate declaration lines in manifest |
| edge_malformed_version_is_refused | malformed version in CLI spec and in manifest pin |
| edge_path_traversal_package_name_is_refused | path-traversal / separator / non-identifier package names, no writes outside project |
| edge_tampered_locked_module_is_refused_before_add_rewrites_the_lock | integrity boundary: tampered locked module is refused and lock is untouched |
| edge_remove_succeeds_when_removed_locked_module_is_missing_or_tampered | failure recovery: removal drops a tampered or missing locked dependency, while a tampered remaining dependency is still refused |
| edge_tree_diamond_dependency_output_is_bounded | resource limit: shared diamond subgraphs print `(already shown)` with bounded output instead of exponential expansion |
| edge_failed_add_and_remove_leave_manifest_and_lock_consistent | failure rollback: a failed manifest write restores the lockfile and hydrated module copies so manifest and lock stay consistent |
| edge_help_lists_every_package_subcommand | `rb --help` and `rb pkg --help` list all package subcommands |
| publish_search_tree_and_update_work_against_a_local_registry_directory | publish idempotence, external registry add/search/tree/update, second update no-op |
| edge_add_preserves_locked_direct_and_transitive_pins_until_update | lock-pin preservation: adding another dependency keeps direct and transitive locked pins until an explicit update |
| edge_remove_makes_package_unimportable | removed package cannot be imported and refuses with a clean resolution error |
| edge_argument_shape_refusals_leave_manifest_and_lock_untouched | boundary: wrong argument counts/names are refused with manifest and lock untouched |
| edge_publish_refuses_changed_contents_at_same_version | duplicate key boundary: republishing changed bytes at the same version is refused without overwriting |
| edge_tampered_cache_entry_is_refused_without_overwrite | integrity boundary: tampered cache entry is refused without overwriting cache, manifest or lock |
| edge_tampered_cache_entry_with_external_registry_leaves_project_modules_untouched | integrity boundary: tampered cache entry against an external registry is refused before any project `modules/` write |
| edge_publish_without_source_lists_all_candidate_paths | missing input / failure assertion: publish names every candidate source path when none exists |
| package::tests::edge_tree_reports_declared_dependency_missing_from_resolution | missing resolution entry: tree returns a named error instead of silently dropping a declared dependency |
| update_dispatch_tests::edge_update_dispatch_preserves_upgrade_alias_outside_projects | update dispatch boundary: bare update outside a project stays self-update, upgrade flags/unknown flags stay self-update, package flags/positionals/inside-project select package update |
| edge_update_alias_rejects_unknown_flag_with_upgrade_parser | failure assertion: `rb update --bogus` reaches the self-updater parser and reports `rb upgrade does not take '--bogus'` |

Test requirements matrix (AGENTS.md §3.2): empty covered (`edge_empty_manifest...`); singleton/boundary covered (argument-shape, publish version conflict); out_of_bounds covered (`edge_path_traversal...`, argument counts); unicode/type mismatch/malformed input covered by path/name/version refusals; duplicate/missing keys covered (`edge_duplicate_dependency_is_refused`, `edge_missing_registry_is_a_named_error`, unresolved-dependency test); resource limit covered by `edge_tree_diamond_dependency_output_is_bounded` (diamond dependency output bounded, shared subgraphs marked); numeric/float boundaries N/A for this CLI file-manifest surface; nesting/recursion exercised through transitive module resolution in the lock-pin test.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass (`FMT_OK`) |
| cargo clippy --all-targets -- -D warnings | pass (0 warnings) |
| cargo test --lib | 1003 passed, 0 failed, 0 ignored |
| cargo test --test package_cli_test | 22 passed, 0 failed, 0 ignored |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-204" | PREFLIGHT CLEAN (build/test sections skipped under preflight; full gate run by dispatcher) |

## Known gaps / follow-ups
- The local registry layout is the existing `modules/<name>/<version>/<name>.rb` directory; HTTPS/ETag registry transport and offline/frozen modes belong to phase-205.
- SemVer range requirements (`^`, `~`, comparators), workspaces and feature flags remain for phase-206.
- `rb update --check`, `rb update --version <tag>`, `rb update --help` and unknown flags retain the self-updater semantics for backward compatibility with `tests/upgrade_test.rs`; bare `rb update` re-resolves package dependencies inside a project and stays the self-updater alias outside one.
