# Phase 206 — Extend the Manifest Resolver with SemVer Ranges, Workspace Members, Dev-Dependencies and Features

## What changed
| File | Lines | What |
|---|---|---|
| src/manifest.rs | +199 −79 | SemVer caret/tilde/comparator requirements, workspace member resolution against one root lockfile, dev-dependency and feature-aware dependency selection, `resolve_for_test`/workspace APIs; test pins now validate the production `redblue.lock` without rewriting it; `[features]` duplicate-header, literal-`feature` name and missing-dependency-list fixes; partial language recovery stops at section headers; workspace conflicts name the member and manifest line; clearer ordering refusal; overflow-safe upper bounds |
| src/analyzer.rs | +32 | Test and feature-aware analyzer entry points using test pins |
| src/interpreter.rs | +82 −35 | Restored `run_isolated_in_with_features` as the public production feature-selection entry point, test-pin isolated VM modes and grouped run options |
| src/lib.rs | +4 −4 | Re-exports `run_isolated_in_with_features` beside the other isolated runners |
| src/testing/harness.rs | +2 −2 | Test harness resolves dev-dependencies and selected features for test files |
| src/package.rs | +20 −13 | CLI requirement parsing routes ranges through `Requirement::parse` (bare versions keep exact-version behavior); frozen-manifest checks and rendering use the extended requirement matcher |
| tests/manifest_test.rs | +643 −5 | Range, workspace, dev-dependency, feature, duplicate-dependency, lockfile, parser-refusal and VM feature-binding tests |
| tests/package_cli_test.rs | +68 | CLI range requirement acceptance and refusal tests |

## Tests added
| Test | Edge class covered |
|---|---|
| semver_range_requirements_select_highest_compatible_version | boundary / highest compatible version for `^`, `~`, comparator, `*`, `=` |
| edge_unsatisfiable_and_empty_semver_ranges_are_refused | empty / unsatisfiable range refusal |
| edge_malformed_and_prerelease_versions_are_refused | malformed input / prerelease version refusal |
| edge_workspace_members_resolve_against_one_deterministic_lockfile | workspace members and deterministic shared lockfile |
| edge_workspace_root_escape_is_refused | workspace-root escape refusal |
| edge_missing_workspace_member_is_refused | missing workspace member refusal |
| edge_workspace_member_without_a_manifest_is_refused | member directory present but no readable manifest |
| edge_dev_dependencies_resolve_for_tests_but_never_for_production | dev-dependency isolation for `rb test` vs `rb run`/`rb vm` |
| edge_test_pins_refuse_a_stale_lockfile | test pins validate production lock and refuse stale pins |
| edge_disabled_and_enabled_features_are_conditional | disabled vs enabled features and unknown-feature refusal |
| edge_production_features_bind_enabled_dependency_on_the_vm | production feature selection binds dependency on analyzer and VM |
| edge_duplicate_dependency_declarations_are_one_module_or_a_conflict | duplicate dependency declarations |
| edge_workspace_root_language_range_is_enforced | workspace root manifest language-range refusal |
| edge_overflowing_requirement_upper_bounds_do_not_become_unbounded | numeric overflow in `~`/`^` upper bounds |
| edge_workspace_member_features_with_the_same_name_enable_every_member_dependency | duplicate feature names across workspace members union their dependencies |
| edge_a_bare_feature_line_in_the_features_section_is_refused | bare `feature` keyword in `[features]` is refused as incomplete |
| edge_a_feature_named_feature_can_be_declared_in_the_features_section | literal feature named `feature` parses and selects its dependency |
| edge_malformed_feature_names_are_refused | malformed feature name refusal message |
| edge_unterminated_feature_and_workspace_lists_are_refused | missing `]` list refusal in features and workspace |
| edge_unknown_feature_on_a_featureless_manifest_names_that_there_are_none | unknown feature refusal on feature-less manifest wording |
| edge_multi_value_dependency_line_is_refused | three-value dependency line refusal message |
| edge_duplicate_workspace_and_features_sections_are_refused | duplicate `[workspace]` and `[features]` headers |
| edge_top_level_fields_after_a_section_are_refused_with_an_ordering_hint | ordering refusal message after `[workspace]`/`[features]` |
| edge_range_requirement_arguments_are_accepted_and_invalid_ranges_refused | CLI `rb add` accepts ranges and refuses malformed/unsatisfiable ranges |
| edge_a_feature_never_hides_a_mandatory_dependency | non-optional dependency named by a feature stays active, including in a module manifest |
| edge_literal_top_level_field_names_can_name_features_without_spaces_around_equals | literal `name`/`version`/`language`/`dependency`/`dev-dependency` feature names parse with `=[...]` and `[...]` spellings |
| edge_a_feature_named_language_does_not_hide_a_recovered_language_refusal | section-aware partial language recovery rejects feature lines as top-level fields |
| edge_feature_names_inside_sections_do_not_become_recovered_self_description | section feature names are not recovered as malformed `name`/`version` |
| edge_workspace_member_dev_dependencies_resolve_for_tests_but_never_for_production | workspace member dev-dependency resolves for tests only and stays out of the production lockfile |
| edge_a_feature_without_a_dependency_list_is_refused | truncated `[features]` declaration without `=`/list is refused; explicit empty list remains valid |
| edge_workspace_conflicts_name_the_member_and_manifest_line | workspace member and root/member conflicts carry member labels and manifest lines |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1004 passed, 0 failed |
| cargo test --test manifest_test | 140 passed, 0 failed |
| cargo test --test package_cli_test | 34 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-206 | pass (PREFLIGHT CLEAN) |

## Invariants touched
- `redblue.manifest` now accepts `^1.2.3`, `~1.2.3`, comparator ranges such as `>=1.2.0 <2.0.0`, `[workspace]` member lists, `dev-dependency` lines and `[features]`; `*` and `=x.y.z` keep their existing resolution behavior.
- `~1.0.0` is now a valid requirement rather than an error; the pre-existing malformed-manifest test now uses `@1.0.0` as its invalid requirement.
- Top-level manifest fields must appear before `[workspace]`/`[features]` sections; a field written after a section is refused with an ordering hint.
- Test pins validate the production resolution against `redblue.lock` and refuse a stale lock without rewriting it; the test-only dev-dependency graph writes no lockfile.
- `run_isolated_in_with_features` is the public production feature-selection runtime entry point, and `analyzer::analyze_in_with_features` is its analyzer counterpart.
- CLI package requirement arguments accept the same range grammar through `Requirement::parse`, while bare positional versions remain exact pins.

## Test matrix coverage
- empty: N/A for language VM; covered for manifest by empty/unsatisfiable range and existing empty-manifest tests.
- singleton: covered by existing single-dependency and single-version tests; workspace/member tests exercise the list path.
- boundary: covered by semver range and workspace tests.
- out_of_bounds: N/A for dependency resolution (no index addressing); workspace escape refusal covers path bounds.
- type_mismatch: N/A for manifest files (line-oriented text grammar); malformed field lines are refused.
- numeric_boundary: covered by existing version numeric-limit tests plus `edge_overflowing_requirement_upper_bounds_do_not_become_unbounded`.
- unicode: N/A for new resolver paths (manifest parser already has BOM/CRLF tests); no new unicode surface.
- nesting_recursion: covered by existing transitive/depth-limit resolver tests; no recursion added.
- duplicate_missing_keys: covered by duplicate-dependency, duplicate-section, and missing-workspace-member/member-manifest tests.
- malformed_input: covered by malformed/prerelease version, empty range, malformed feature name, unterminated list, three-value line, bare `feature` line, and missing-dependency-list feature refusals.
- resource_limit: no new unbounded resources; existing resolution step/depth limits remain enforced.

## Known gaps / follow-ups
- `rb` CLI feature-selection flags are not added; features are selected through the manifest resolver/analyzer/test-harness APIs.
