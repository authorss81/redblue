# Phase 202 — Add Fast Binary Self-Update (`rb upgrade` / `rb update`) and Outdated-Version Notice

## What changed
| File | Lines | What |
|---|---|---|
| src/upgrade.rs | +1075 | New updater module: version parse/compare, platform asset selection, release JSON parsing through the language's JSON reader, fail-closed digest/checksum validation (GitHub asset digest with `.sha256` fallback), TTL cache (including failed checks), CI/TTY notice guard, size-capped download, permission-preserving atomic install staging, testable `apply_release` |
| src/runtime.rs | +8 | `pub(crate)` JSON-document wrapper so the updater reuses the language's reader |
| src/lib.rs | +14 −0 | Register `upgrade`; dispatch `rb upgrade` / `rb update`; print the notice on interactive start; document the command in `rb help` |
| tests/upgrade_test.rs | +455 | 20 integration tests covering the updater edges and both CLI spellings |
| tests/fixtures/github_release_v0.15.1.json | +115 | Recorded real GitHub release response (nested `uploader` objects and `sha256:` digests) |
| src/bytecode/format.rs | ±6 | Re-point NATIVE.md citation test at the shifted `src/lib.rs` lines |
| NATIVE.md | ±2 | Move the `src/lib.rs` line citations with the inserted code |

## Tests added
| Test | Edge class covered |
|---|---|
| upgrade_help_documents_check_and_version | CLI help surface; both `upgrade` and `update` |
| edge_version_parse_rejects_empty_and_malformed | empty, malformed input, type mismatch (non-numeric parts) |
| edge_version_parsing_boundaries | boundary, numeric boundary (`u64::MAX` accepted / one past rejected), leading zeroes |
| edge_version_comparison_is_lexicographic | boundary / singleton comparisons |
| edge_asset_selection_by_platform | platform asset selection (x86_64 Windows `rb.exe`, x86_64 Linux `rb`; macOS and non-x86_64 combinations refused rather than mapped onto an incompatible binary) |
| edge_outdated_notice_only_for_older_versions | notice formatting, older/equal/newer boundary |
| edge_notice_suppressed_in_ci_and_non_terminal | CI and TTY guard |
| edge_cache_ttl_throttles_checks | TTL boundary, clock skew, cache round-trip |
| edge_notice_is_throttled_after_the_first_print | notice throttling per release; never notifies an up-to-date binary |
| edge_cache_refresh_preserves_the_notice_throttle | a TTL refresh of the same release keeps `notified`; a different release clears it |
| edge_cache_parse_rejects_malformed_state | malformed input, missing keys |
| edge_windows_self_replace_staging_paths | Windows self-replace staging (`rb.exe.new` / `rb.exe.old`) |
| edge_install_replaces_the_destination_and_removes_staging | successful atomic install: destination bytes replaced, staged/backup paths gone, mode preserved |
| edge_install_rejects_a_staging_collision | a directory at the staging path makes the write fail cleanly |
| edge_install_rejects_a_read_only_directory | a read-only destination directory refuses the install and leaves the original binary intact |
| edge_download_rejects_empty_and_corrupt_bytes | empty payload, missing checksum (fail closed), corrupt/malformed checksum |
| edge_read_capped_rejects_declared_and_actual_oversize | both download size caps: an oversized `Content-Length` and an oversized actual body; a body exactly at the limit is accepted |
| edge_failed_update_check_is_negatively_cached | a failed notice check writes `checked_at = now`, `latest = None`; a fresh negative cache suppresses the next network call |
| edge_successful_update_check_records_latest | a successful notice check writes the latest release into the cache |
| edge_apply_release_installs_a_local_release | `run`'s install path with a mocked local release and checksum; destination swapped locally |
| edge_apply_release_installs_from_a_github_asset_digest | production path: installs from the `sha256:<hex>` digest GitHub returns for the current `rb`/`rb.exe`-only release workflow |
| edge_apply_release_refuses_a_release_without_a_checksum | asserts a failure when the release publishes neither a digest nor a checksum |
| edge_explicit_version_installs_even_when_not_newer | `--version` installs exactly the named release (reinstall/downgrade) |
| edge_check_with_explicit_version_reports_that_release | `--check --version` reports the named release without downloading |
| edge_release_json_parsing_selects_assets | happy-path release JSON and asset lookup |
| edge_release_json_from_recorded_github_response_keeps_nested_assets | recorded real GitHub response with nested `uploader` objects and `sha256:` digests; asserts both assets survive |
| edge_release_json_rejects_missing_or_bad_tag | malformed input, missing tag |
| edge_release_json_handles_a_string_ending_in_an_escaped_backslash | a JSON string ending in `\\` does not stall the pair splitter |
| edge_release_json_rejects_deep_nesting | 10,000-level arrays and objects are refused by the JSON depth limit |
| edge_upgrade_args_parse_check_and_version | `--check`, `--version <tag>`, `--version=<tag>`, `--help` |
| edge_upgrade_args_reject_unknown_or_incomplete_flags | asserts failure for unknown/incomplete flags |
| edge_upgrade_cli_rejects_unknown_flag_without_network | asserts failure through the real binary for both spellings |

## Test matrix
| Row | Status |
|---|---|
| empty | covered — empty version, empty download, empty cache, empty release JSON |
| singleton | covered — a one-component version is rejected; a single-asset release parses |
| boundary | covered — TTL edge and version ordering edges |
| out_of_bounds | N/A — the updater indexes no user collection; version-component overflow is covered under numeric boundary |
| type_mismatch | N/A — CLI input is text; non-numeric version parts and unknown flags are rejected |
| numeric_boundary | covered — `u64::MAX` accepted, `u64::MAX + 1` rejected |
| unicode | N/A — no new unicode-sensitive behaviour; version/asset/checksum text is ASCII by contract |
| nesting_recursion | covered — the shared JSON reader has a 128-level depth limit, so a crafted release response cannot overflow the stack |
| duplicate_missing_keys | covered — missing release tag and missing cache `checked_at` are rejected |
| malformed_input | covered — malformed version, release JSON, checksum and flag forms |
| resource_limit | covered — declared and actual download sizes are capped (tested on both branches); network calls have connect/total timeouts; unwritable destination reported |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --check | pass |
| cargo clippy -- -D warnings | pass |
| cargo test --lib | 813 passed, 0 failed |
| cargo test --test upgrade_test | 23 passed, 0 failed |
| cargo test --test version_surface_test | 5 passed, 0 failed |
| rbops/verify.sh phase-202 (preflight) | pass — preflight clean, 32 rust tests / 31 edge / 34 failure assertions |

## Invariants touched
- None. `rb` remains the binary name and `.rb` the source extension; no language surface changed.
- New behaviour: `rb upgrade` / `rb update` update the binary; only a bare interactive REPL start (no subcommand) may print a cached notice to stderr. `rb run`, `rb test` and every other subcommand are silent, and CI is unaffected (stderr must be a terminal and `CI`/`RB_NO_UPDATE_CHECK` unset).

## Known gaps / follow-ups
- The updater verifies against the `sha256:<hex>` digest GitHub computes and returns for every release asset, so the current `rb` / `rb.exe`-only release workflow is verifiable without a separate `.sha256` asset. A `<asset>.sha256` asset is still accepted as a fallback. Releases that publish neither are refused before the binary is downloaded.
- The interactive notice performs a network check only when the TTL cache is stale and stderr is a TTY. A failed check is now negatively cached for the TTL, so an offline terminal user does not pay the connect timeout on every command. If neither `HOME` nor `XDG_CACHE_HOME` is set, caching is skipped rather than writing to a shared temporary directory.
- `rb upgrade --version <tag>` installs exactly the named release, including a reinstall or a deliberate downgrade; the latest-release path still installs only when the target is strictly newer.
- Release JSON is parsed with the language's own reader (`crate::runtime::parse_json_document`), so nested `uploader` objects cannot truncate the asset list, and the reader refuses nesting deeper than 128 levels.
- The updater maps only the platforms the release workflow actually builds (x86_64 Linux and x86_64 Windows). macOS and every aarch64/arm64 combination are refused rather than handed the x86_64 Linux binary.
