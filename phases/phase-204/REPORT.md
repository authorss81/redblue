# Phase 204 — Add the Package Lifecycle CLI (`rb install`, `rb add`, `rb remove`, `rb update`, `rb search`, `rb tree`, `rb publish`)

## What changed
| File | Lines | What |
|---|---|---|
| src/pkg.rs | +1333 | Package lifecycle engine over the existing manifest/resolver/lockfile: `install`, `add`, `remove`, `update`, `search`, `tree`, `publish`; local registry options, deterministic manifest/lock writes, CRLF/BOM-preserving manifest rewrite, lockfile-preserving resolution with integrity verification, stale hydrated-module and cache pruning on removal, immutable publish (refuses overwrite of an existing version with different bytes), module and content-addressed cache hydration, named errors, pin-preserving re-add, cycle/diamond-bounded tree rendering, transactional hydration/removal rollback including created-directory cleanup. |
| src/lib.rs | +94 −2 | Exposes `pkg`, dispatches the package subcommands and `rb pkg <command>` aliases, keeps bare `rb update` on the self-update command with explicit `rb update --packages` for package updates, and lists every package subcommand in `rb --help`. |
| tests/pkg_cli_test.rs | +1295 | 28 integration tests driving the real `rb` binary against scratch registries and projects, including lock-pin preservation, immutable publish, no-manifest install, CRLF rewrite, rollback directory cleanup, remove pruning, missing-dependency refusal, unreadable stale-target refusal, and tree depth truncation. |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | +2 −2 | Marks PKG-001 resolved by phase-204 and narrows PKG-004 to the signing/typosquatting/audit remainder. |

## Reproduction (before → after)
Before, `rb install foo` fell through to the usage banner:

```
$ ./target/debug/rb install foo; echo EXIT:$?
Redblue v0.25.0 - A programming language as readable as plain English
Usage:
  ...
EXIT:1
```

After, the same command reports a named package resolution error and leaves the manifest untouched:

```
$ ./target/debug/rb install MissingPkg
Error: Cannot resolve dependency 'MissingPkg': no version of 'MissingPkg' is published
EXIT:1
```

A successful `rb add Foo` against a local registry writes `dependency Foo *` to `redblue.manifest`, pins `module Foo 1.0.0 modules/Foo/1.0.0/Foo.rb sha256:...` in `redblue.lock`, hydrates `modules/Foo/1.0.0/Foo.rb` and the content-addressed cache, and is byte-identical on a second run. A later publication of `Bar 2.0.0` does not move an already-locked `Bar 1.0.0` on a subsequent `rb add Foo`; only `rb update --packages` deliberately re-resolves.

## Tests added
| Test | Edge class covered |
|---|---|
| edge_install_unknown_package_exits_nonzero_with_a_named_error | missing package: named error instead of usage banner |
| edge_add_and_remove_rewrite_manifest_and_lock_idempotently | deterministic rewrite + idempotent second add/remove + cache hydration |
| edge_empty_manifest_resolves_to_nothing_and_install_is_a_noop | empty manifest / zero dependencies |
| edge_missing_registry_is_a_named_error_without_mutating_the_manifest | resource / missing registry, no partial manifest mutation |
| edge_duplicate_dependency_is_collapsed_not_repeated | duplicate dependency key collapses to one deterministic line |
| edge_malformed_version_is_refused_and_leaves_the_manifest_untouched | malformed version requirement (`@1.0`, `=1.0`, space form, leading zero) |
| edge_path_traversal_package_name_is_refused | path traversal names refused for add/remove |
| edge_publish_search_tree_and_pkg_aliases_work_on_a_local_registry | publish/search/tree/install/remove via `rb pkg` aliases |
| edge_update_rewrites_the_lock_to_the_newest_matching_version | update moves `*` lock pin from 1.0.0 to 2.0.0 and is idempotent |
| edge_publish_refuses_a_package_without_a_manifest_or_source | malformed/missing publish inputs refused with named errors |
| edge_help_lists_every_package_subcommand | help surface and preserved upgrade alias help; both help surfaces agree on self-update vs `--packages` |
| edge_add_existing_pinned_dependency_keeps_its_pin | bare re-add preserves an exact pin; explicit `@version` updates it |
| edge_tree_marks_a_dependency_cycle | two-module cyclic registry renders a `(cycle)` marker |
| edge_tree_dedupes_a_diamond_graph_bounded_output | 30-module diamond renders bounded output with `(already listed)` markers |
| edge_tree_truncates_a_very_deep_dependency_chain | deep chain stops at `MAX_TREE_DEPTH` with a truncation marker |
| edge_remove_missing_dependency_is_a_named_error | removing an undeclared dependency fails with a named error and leaves the manifest untouched |
| edge_remove_unreadable_stale_module_target_is_an_error_not_a_skip | unreadable stale module target is a named error that rolls the manifest/lock back |
| edge_failed_hydration_rolls_back_module_files | failed cache write rolls back hydrated module files and created module directories, leaving manifest/lock untouched |
| edge_package_command_refusal_is_an_err_result | asserts a failure is produced as `Result::Err` and no manifest is created |
| edge_manifest_comments_and_blank_lines_survive_a_rewrite | comments, blank lines, and fixed-point rewrite survive add/remove |
| edge_add_preserves_unrelated_locked_dependency_when_registry_publishes_newer | published newer transitive version does not move an unrelated locked pin, hydrated module, or `tree` output |
| edge_publish_refuses_to_overwrite_an_existing_version | immutable published version: changed source/manifest refused with a bump-version error; identical republish idempotent |
| edge_install_without_a_manifest_does_not_create_one | bare install in an empty directory creates neither manifest nor lock |
| edge_crlf_manifest_preserves_line_endings_and_comments | CRLF line endings, blank lines, and comments preserved across add/remove |
| edge_remove_prunes_hydrated_module_and_cache | remove deletes hydrated module files, emptied directories, cache entry, and stale lock |
| edge_failed_lockfile_commit_rolls_back_hydration_and_manifest | failed lock commit rolls back module/cache files and created directories, manifest bytes, and leaves blocking path intact |
| edge_unreadable_module_manifest_is_a_named_error | unreadable module manifest is a named error with no partial hydration |
| edge_search_reports_a_non_utf8_registry_entry | non-UTF-8 registry directory name is refused with a named error |
| edge_bare_update_still_self_updates (src/lib.rs) | bare `rb update` and upgrade flags route to self-update; `--packages` routes to package update |

## Test matrix
| Row | Status |
|---|---|
| empty | covered — empty manifest resolves to nothing, install is a no-op, missing manifest install creates no manifest/lock |
| singleton | covered — one dependency add/remove/update, lock pin preservation, and removal pruning |
| boundary | covered — first vs second idempotent add/remove; empty vs one-dependency manifest; same-version vs bumped publish |
| out_of_bounds | N/A — no indexed collection or numeric index is introduced by this phase |
| type_mismatch | N/A — the CLI takes text package specs; malformed types are covered as malformed versions/names |
| numeric_boundary | N/A — versions are delegated to the existing `Version::parse` (leading-zero rejection covered) |
| unicode | N/A for package text — package names remain restricted by the existing ASCII module-name grammar; CRLF manifest encoding is covered under malformed input (`edge_crlf_manifest_preserves_line_endings_and_comments`) |
| nesting_recursion | covered — tree rendering walks nested module manifests and marks cycles via its stack; `edge_tree_marks_a_dependency_cycle` asserts the `(cycle)` line |
| duplicate_missing_keys | covered — duplicate dependency collapses; repeated diamond branches dedupe; missing package/registry/manifest/source produce named errors |
| malformed_input | covered — malformed version, path traversal name, malformed/missing manifest, CRLF manifest rewrite, missing source, missing version, non-UTF-8 registry entry, and mismatched lock digests/versions |
| resource_limit | covered — diamond tree output is bounded by per-module deduplication; missing registry/manifest/source and cache/lock write failures return checked errors and roll back partial hydration and created directories |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 887 passed, 0 failed |
| cargo test --test pkg_cli_test | 28 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-204 | pass |

## Invariants touched
- None. The language surface, `.rb` source extension, `Value` and `Error` variants, and existing manifest/lockfile resolver semantics are unchanged.
- New CLI behaviour: package commands operate on `redblue.manifest`/`redblue.lock` against a local registry directory. Non-update commands preserve existing lock pins (and verify their integrity), while `rb update --packages` deliberately re-resolves. Bare `rb update` and `rb update --check/--version/--help` stay the self-update surface from Phase 202, while `rb update --packages` (and `rb pkg update`) is the package update command.

## Known gaps / follow-ups
- Remote HTTPS registry transport (`authorss81/rb-pkg` index, ETags, `--offline`/`--frozen`) remains PKG-002 in `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md`; this phase implements the local-registry lifecycle only.
- `rb publish` publishes the package source plus its manifest to the local registry and refuses mutating an already-published version; remote signing/provenance and typosquatting checks remain PKG-004.
