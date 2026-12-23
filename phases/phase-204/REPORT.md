# Phase 204 — Add the Package Lifecycle CLI (`rb install`, `rb add`, `rb remove`, `rb update`, `rb search`, `rb tree`, `rb publish`)

## What changed
| File | Lines | What |
|---|---|---|
| src/package.rs | new (+146 −51 for round-1 review fixes; +58 −9 for round-2 review fixes) | Implements the package lifecycle commands (`install`, `add`, `remove`, `update`, `search`, `tree`, `publish` and `pkg` aliases): manifest parsing/rendering, project/registry discovery, deterministic resolution against a local `DirRegistry`, lock-pin preservation for non-update commands (including transitive pins via `PinnedRegistry`), content-addressed cache validation before any cache write or project module copy, idempotent lock/manifest writes, named errors for every refusal, and an explicit refusal for a declared dependency missing from the resolution instead of silently omitting its tree line. Manifest edits append or delete only the affected `dependency` line, preserving comments, blank lines, line endings, BOMs and the author's ordering. `rb remove` drops the dependency before resolving and validates only still-present locked modules against the old lock, so broken/missing removed modules cannot trap the user. `rb update` now backs up and rolls back its hydrated project modules and lockfile together just like `rb add`/`rb remove`; `rb publish` backs up and rolls back the version module and manifest as one write and reports an existing module with a missing manifest as a named incomplete-publish error naming the wedged path; `rb tree` validates the lockfile so it agrees with `rb add`/`rb install` and the runtime; cache validation is a full pass over every staged module before writing any missing entry. `rb tree` tracks fully rendered modules so shared diamond subgraphs print `(already shown)` once instead of expanding exponentially. Cache validation and `write_if_changed` now propagate every non-`NotFound` read error as `Error::Io`, and treat a dangling symlink or other unreadable existing path as a refusal instead of an absent file, so an unreadable tampered cache entry is never overwritten and a dangling symlink cannot redirect a cache write. |
| src/lib.rs | +144 −1 (plus review fixes) | Declares `package`, dispatches the package subcommands before the legacy argument-count switch, keeps `rb update` on the self-updater alias path outside a project and for `--check`/`--version`/`--help`/unknown flags or a bare positional argument (routing to the package updater only with package flags or a bare update inside a project), refuses a bare `--` and `--registry`/`--cache` without a non-flag directory value via that self-updater argument parser (so `rb update --registry --check` stays self-update), and lists the package subcommands while documenting `rb update` as the `rb upgrade` alias. |
| src/manifest.rs | +1 −1 | Exposes the existing `check_lockfile` helper as `pub(crate)` so `rb add` refuses to re-bless a tampered locked module before rewriting the lock. |
| tests/package_cli_test.rs | new (+334 review tests, 33 total) | 33 integration tests driving the real `rb` binary against scratch projects under `target/tmp/package-cli-test/`, covering the full lifecycle, comment/BOM/CRLF-preserving manifest edits, manifest-only version cache separation, lock-pin preservation, external-registry cache tampering (including no partial cache writes across a multi-module resolution), unreadable and dangling-symlink cache entries, tree/lock disagreement, add/remove/update/publish rollback, incomplete-publish diagnosis (including a writable manifest with no module file), dangling-symlink lockfile survival, and the required edge cases. |
| tests/upgrade_test.rs | +19 (+25 review tests, 26 total) | Adds non-vacuous assertions that `rb update --bogus`, a bare `rb update --`, `rb update --registry --check`/`--cache --help`, a bare positional `rb update Foo`, and `rb update --registry`/`--cache` with no value stay on the self-updater argument parser (`rb upgrade does not take '…'`), not the package parser or a missing-project error. |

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
| edge_unreadable_cache_entry_is_refused_without_overwrite | filesystem error boundary: a write-only cache entry whose read fails with PermissionDenied is refused as an I/O error without overwriting cache, manifest or lock |
| edge_dangling_symlink_cache_entry_is_refused_without_creating_target | symlink boundary: a dangling symlink cache entry is refused without creating the link target or replacing the symlink |
| edge_tampered_cache_entry_with_external_registry_leaves_project_modules_untouched | integrity boundary: tampered cache entry against an external registry is refused before any project `modules/` write |
| edge_publish_without_source_lists_all_candidate_paths | missing input / failure assertion: publish names every candidate source path when none exists |
| package::tests::edge_tree_reports_declared_dependency_missing_from_resolution | missing resolution entry: tree returns a named error instead of silently dropping a declared dependency |
| update_dispatch_tests::edge_update_dispatch_preserves_upgrade_alias_outside_projects | update dispatch boundary: bare update outside a project stays self-update, upgrade flags/unknown flags/bare positionals stay self-update, package flags (including with a trailing positional) and inside-project bare update select package update |
| edge_update_alias_rejects_unknown_flag_with_upgrade_parser | failure assertion: `rb update --bogus` reaches the self-updater parser and reports `rb upgrade does not take '--bogus'` |
| edge_add_and_remove_preserve_crlf_manifest_line_endings | line-ending boundary: CRLF manifest add/remove preserves CRLF bytes and parses cleanly |
| edge_add_and_remove_preserve_bom_prefixed_manifest | BOM boundary: BOM-prefixed manifest without trailing newline add/remove preserves BOM and parses cleanly |
| edge_tree_refuses_lockfile_disagreement_with_manifest_pin | lock integrity: `rb tree` refuses a manifest pin contradicting `redblue.lock` and prints no new version |
| edge_tampered_later_cache_entry_leaves_earlier_cache_entry_unwritten | failure atomicity: a tampered later cache entry refuses before writing earlier modules' missing cache entries |
| edge_publish_reports_incomplete_version_directory_by_path | incomplete publish diagnosis: existing module with missing manifest refuses with the wedged manifest path for identical and changed source |
| edge_failed_publish_second_write_rolls_back_version_file | publish rollback: a failed manifest write rolls back the already-written module file |
| edge_failed_update_rolls_back_hydrated_modules_and_lock | update rollback: a failed lock write rolls back the newly hydrated module and leaves manifest/lock consistent |
| edge_update_alias_refuses_bare_separator_and_missing_flag_value | CLI boundary: bare `--`, valueless `--registry`/`--cache`, and `--registry`/`--cache` followed by another flag on `rb update` reach the self-updater argument parser |
| update_dispatch_tests::edge_update_dispatch_refuses_bare_separator_and_missing_flag_values | dispatch boundary: bare `--`, valueless package flags, and a package flag followed by another flag (`--registry --check`, `--cache --help`, `--registry --cache reg`) never select the package updater, with or without a project |
| edge_publish_refuses_writable_manifest_without_module_file | incomplete publish boundary: a writable manifest with no module file is refused naming the incomplete version's missing module path without rewriting the manifest or creating the module |
| edge_dangling_symlink_lockfile_survives_failed_add | symlink boundary: a dangling lockfile symlink makes `rb add` refuse naming the unreadable lockfile while preserving the symlink and creating no target |
| edge_update_alias_rejects_bare_positional_with_upgrade_parser | failure assertion / dispatch boundary: `rb update Foo` and `rb update Foo --check` stay on the self-updater argument parser and report `rb upgrade does not take 'Foo'` |

Test requirements matrix (AGENTS.md §3.2): empty covered (`edge_empty_manifest...`); singleton/boundary covered (argument-shape, publish version conflict); out_of_bounds covered (`edge_path_traversal...`, argument counts); unicode/type mismatch/malformed input covered by path/name/version refusals; duplicate/missing keys covered (`edge_duplicate_dependency_is_refused`, `edge_missing_registry_is_a_named_error`, unresolved-dependency test); resource limit covered by `edge_tree_diamond_dependency_output_is_bounded` (diamond dependency output bounded, shared subgraphs marked); numeric/float boundaries N/A for this CLI file-manifest surface; nesting/recursion exercised through transitive module resolution in the lock-pin test.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass (`FMT_OK`) |
| cargo clippy --all-targets -- -D warnings | pass (0 warnings) |
| cargo test (full gate suite) | 4699 passed in the last full run, plus 1 new round-4 upgrade test (4700 expected); dispatcher re-runs the full gate |
| cargo test --lib | 1004 passed, 0 failed, 0 ignored |
| cargo test --test package_cli_test | 33 passed, 0 failed, 0 ignored |
| cargo test --test upgrade_test | 26 passed, 0 failed, 0 ignored |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-204" | PREFLIGHT CLEAN (build/test sections skipped under preflight; full gate run by dispatcher) |

## Known gaps / follow-ups
- The local registry layout is the existing `modules/<name>/<version>/<name>.rb` directory; HTTPS/ETag registry transport and offline/frozen modes belong to phase-205.
- SemVer range requirements (`^`, `~`, comparators), workspaces and feature flags remain for phase-206.
- `rb update --check`, `rb update --version <tag>`, `rb update --help`, unknown flags and bare positional arguments retain the self-updater semantics for backward compatibility with `tests/upgrade_test.rs`; bare `rb update` re-resolves package dependencies inside a project and stays the self-updater alias outside one.
