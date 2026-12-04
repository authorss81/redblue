# Phase 136 — Add Wave 1 Ecosystem Stdlib & Cross-Engine Compatibility Conformance Tests

## What changed

| File | Lines | What |
|---|---|---|
| src/cli.rs | +19 −0 | `wave1_features()` publishes the stable Wave 1 capability identifiers the CLI advertises |
| src/lib.rs | +13 −1 | `rb features` prints one capability per line; help lists the command; `cli` is public so the conformance suite binds the output to `wave1_features()` |
| src/bytecode/format.rs | +6 −6 | re-anchored the `src/lib.rs` line citations after the new CLI arm shifted them |
| NATIVE.md | +1 −1 | re-anchored the same `src/lib.rs` citations |
| tests/wave1_conformance_test.rs | new | seven tests: CLI feature discovery, a real `rb.toml` package using `toml.parse`, `keys`/`values`, `text.slice` and an aliased module import, and a pinned `redblue.manifest` dependency resolved through `import` on both `rb run` and `rb vm` |

## Tests added

| Test | Edge class covered |
|---|---|
| wave1_cli_discovers_version_and_features | discovery surface; version names the crate version |
| wave1_package_runs_identically_on_both_engines | happy path across `rb run` and `rb vm` |
| edge_manifest_pin_selects_the_imported_version_on_both_engines | dependency pin: two published versions, the pinned one answers on both engines and the lockfile records it |
| edge_module_alias_resolution_on_both_engines | module alias plus the module's own name |
| edge_record_keys_values_iteration_order_on_both_engines | empty record, insertion order, nested list value |
| edge_missing_module_is_a_clean_error_on_both_engines | failure is produced: missing module named cleanly on both engines, no panic |
| edge_text_slice_boundaries_on_both_engines | empty, full and last-character slice boundaries |

## Edge-case matrix

| Row | Status |
|---|---|
| empty | covered — `toml.parse("")` enumerates to zero keys and a zero-length slice answers `""` |
| singleton | covered — the module alias test has one exported member and one manifest first field |
| boundary | covered — slice start `0`, full length, and `length - 1` |
| out_of_bounds | N/A — this phase adds no indexing; out-of-range slicing is already refused by the `text.slice` builtin suite |
| type_mismatch | N/A — the fixture passes the types each builtin documents; type refusals belong to the builtin suites |
| numeric_boundary | N/A — no arithmetic is added or changed |
| unicode | N/A — the fixture's text is ASCII; character-indexed Unicode slicing is pinned by `text_slicing_search_test.rs` |
| nesting_recursion | covered — the parsed manifest's `features` field is a list inside a record |
| duplicate_missing_keys | covered — the missing-module test asserts the missing case; duplicate TOML keys remain `toml.parse`'s refusal |
| malformed_input | N/A — no parser is added; malformed TOML stays `toml.parse`'s refusal and is covered by `data_formats_test.rs` |
| resource_limit | N/A — the suite runs fixed tiny programs; no new unbounded loop or recursion is introduced |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --check | pass |
| cargo clippy -- -D warnings | pass |
| cargo test | 3537 passed, 0 failed (full suite); 734 passed, 0 failed (`cargo test --lib`); 7 passed, 0 failed (`cargo test --test wave1_conformance_test`) |
| rbops/verify.sh | pass |

## Invariants touched

- None. `rb features` is a new read-only CLI discovery command; no language syntax, `Value` variant, or `Error` variant changed.

## Known gaps / follow-ups

- None. The suite deliberately drives the shipped `rb` binary so it proves the same package is accepted by both engines, not just by two in-process entry points.
