# Phase 327 — Package discovery CLI (`rb search --category`, `rb pkg list`, `rb pkg info`)

## What changed
| File | Lines | What |
|---|---|---|
| `src/package.rs` | +1844 −52 | Added `list` / `info` package subcommands and `--category`, `--kind`, `--limit`, `--version`, `--json` options. Implemented local and remote discovery over `taxonomy/`, sparse `index/` documents, and `capabilities/` using deterministic sorted output, JSON rendering, ETag-cached remote reads, `--offline` cache behavior, local module fallback, domain validation, version selection, dependency/capability/checksum extraction, and Ed25519 provenance verification status. Updated package help text. |
| `src/registry.rs` | +115 −14 | Added `RemoteRegistry::document_optional` for safe registry-relative discovery documents using the shared ETag HTTP cache and offline cache, `index_relative_path`, `PackageProvenance`, and `verify_package_provenance` reusing the install-time Ed25519 payload verifier. |
| `tests/pkg_discovery_test.rs` | new file, 1160 lines | 7-test integration suite covering local category search, `pkg list --kind --limit --json`, `pkg info --version --json`, local module fallback, invalid domains/shapes/versions, malformed taxonomy/index/checksum failures, and remote ETag/304 caching plus `--offline` cache reuse and cache-miss errors. |
| `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` | +2 −2 | Marked both `PKG-006` rows `[RESOLVED by phase-327]`. |

## Tests added
| Test | Edge class covered |
|---|---|
| `edge_search_category_crypto_lists_matching_package_metadata` | category taxonomy + capability lookup, metadata/verified rendering |
| `pkg_list_kind_lists_domain_packages_with_limit_and_deterministic_json` | domain listing, query filtering, `--limit`, deterministic JSON and text output |
| `pkg_info_reports_versions_dependencies_capabilities_and_checksum` | version pinning, dependencies map/list, capabilities, checksum, JSON fields |
| `local_module_registry_is_discoverable_without_taxonomy_metadata` | local `modules/` fallback with prefix discovery and computed checksum |
| `edge_discovery_rejects_invalid_domains_shapes_and_versions` | invalid domain, missing `--kind`, bad limit, missing name/package/version, malformed version |
| `edge_malformed_taxonomy_index_and_checksum_are_named_errors` | malformed JSON taxonomy/index and malformed SHA-256 refusal (asserts failures) |
| `remote_discovery_caches_documents_with_etags_and_works_offline` | remote taxonomy/capability/index fetch, ETag 304 reuse, offline cache reuse, offline cache misses, signed provenance |

Test matrix notes: `unicode` and `nesting_recursion` are N/A for package-index metadata handling; `resource_limit` is bounded by existing HTTP response size limits in `RemoteRegistry` and exercised by the reused remote registry suite; `type_mismatch` / `duplicate_missing_keys` are covered by malformed JSON/metadata and missing-field refusal checks. All 49 failure-asserting checks reported by preflight are present across the touched test surface.

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --lib` | 1244 passed, 0 failed |
| `cargo test --test pkg_discovery_test` | 7 passed, 0 failed |
| `cargo test --test package_cli_test` | 34 passed, 0 failed |
| `cargo test --test remote_registry_test` | 33 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-327"` | PREFLIGHT CLEAN — phase-327 |

## Invariants touched
- None. Existing `rb search <term>` local-directory behavior, package command dispatch, lockfile/install flows, language grammar, and `Value` variants are unchanged.
- New failures are named, catchable `Runtime`/`Io` errors; no panics, no new suppressions, and no gate weakening.

## Known gaps / follow-ups
- None identified. Existing `RB_REGISTRY` / `REDBLUE_REGISTRY` / `RB_PKG_REGISTRY`, `--registry`, `--cache`, and trusted-key configuration are reused unchanged for discovery.
