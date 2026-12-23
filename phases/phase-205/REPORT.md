# Phase 205 — Add a Remote HTTPS Registry Client with ETag Caching and `--offline`/`--frozen`

## What changed
| File | Lines | What |
|---|---|---|
| src/registry.rs | new (+912) | Adds `RemoteRegistry`, an HTTP(S) registry client implementing `Registry`. Resolves sparse indexes at `index/<aa>/<bb>/<canonical-name>.json` (plus `capabilities/<concept_id>.json` helper), parses array/map version indexes (`url`/`download`/`download_url`, `sha256`/`checksum`/`digest`, optional inline or URL manifest with checksum), requires any index `path` to equal the canonical `modules/<name>/<version>/<name>.rb`, verifies inline, downloaded and cached manifests against `manifest_sha256`, verifies content-cache entries against the directory's `module_digest` content address, caches each response body and ETag under `<cache>/http/<sha256(url)>.body`/`.etag`, sends `If-None-Match`, reuses cached bodies on `304`, bounds offline cache reads by the same response-size limit, returns named errors for 404/malformed JSON/unreachable server/oversize/truncated bodies/offline miss, verifies artifact SHA-256 against the index and module digest against `redblue.lock` before writing any artifact cache entry, and supports offline fallback to the content-addressed `<cache>/<digest>/<Name>.rb` cache. |
| src/manifest.rs | +216 −10 | Adds an optional `Registry::registry_error()` hook and resolver error checks so transport/integrity failures are named instead of folded into "unpublished"; exposes `module_digest` to the registry client; adds `ProjectRegistry` used by project resolution to fall back to lock-verified content-cache bytes/import paths when a locked module is absent from `modules/`, while project files still win and tampering is still refused by the lock check; reads the persisted `redblue.cache` pointer so runtime fallback honours `--cache`. |
| src/package.rs | +418 −79 | Adds `--offline` and `--frozen` parsing/help; classifies `--registry` as a remote `http://`/`https://` URL or local directory; builds a `CliRegistry` over either `DirRegistry` or `RemoteRegistry`; passes lock entries into the remote client; enforces frozen manifest-pin and byte-exact lock checks before mutation/network; refactors hydration to read module bytes/manifests through the `Registry` trait so remote installs hydrate both project modules and the content-addressed cache; persists an explicitly selected `--cache` directory in `redblue.cache` (with rollback on failed writes) and reuses it in later package/runtime lookups. |
| src/lib.rs | +6 | Declares `pub mod registry`; routes `rb update --offline`/`--frozen` to the package updater. |
| tests/remote_registry_test.rs | new (+1320, 25 integration tests) | Loopback HTTP test server with ETag/conditional-request support drives the real `rb` binary through successful installs, ETag 304 reuse, empty index/body, index and artifact 404s, truncated downloads, index and lock checksum mismatches, manifest_url and inline manifest checksum mismatches, cached manifest re-verification against each entry pin, tampered cached-manifest refusal offline with and without an index pin, inline manifests, canonical-path enforcement for non-traversing malicious paths, versions-object indexes, oversize index/artifact rejection, offline cache miss/hit, frozen drift, runtime `import` from lock + content cache with project modules removed, persisted `--cache` runtime fallback, and direct `RemoteRegistry::capability` valid/invalid-id calls. |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_etag_304_reuses_cached_index | ETag cache round-trip: first install stores index + ETag under cache; second install sends `If-None-Match` and reuses the cached index on 304, then hydrates lock/modules |
| edge_empty_index_is_refused | Empty index (`versions: []`) is a named unpublished-package error with no lock/modules written |
| edge_empty_index_body_is_a_named_json_error | Empty/malformed index body produces a named JSON error and leaves no cache entry or lock |
| edge_index_404_is_a_named_error | Index fetch 404 is a named error naming the module and 404/not found |
| edge_artifact_404_is_a_named_error | Artifact fetch 404 is a named error and caches no artifact bytes |
| edge_truncated_download_is_refused_without_partial_cache_entry | Declared Content-Length longer than received body is refused (`truncated`) and leaves no partial cache entry |
| edge_checksum_mismatch_is_refused_before_caching | Index SHA-256 mismatch refuses with a named integrity/checksum error before artifact cache write |
| edge_lock_checksum_mismatch_is_refused_without_caching_artifact | Downloaded artifact whose digest differs from `redblue.lock` is refused with a named integrity error naming the lock and leaves no cache entry |
| edge_offline_cache_miss_is_named_and_does_not_call_network | `--offline` with empty cache fails with named offline cache-miss error and makes zero HTTP requests |
| edge_offline_reuses_cached_index_and_artifact_without_network | After wiping lock/modules and stopping the server, `--offline` install resolves from cached index/artifact and recreates lock/modules |
| edge_frozen_refuses_lockfile_and_manifest_drift | `--frozen` refuses lock drift when a newer version exists and manifest/lock pin drift, naming `--frozen` and leaving the lockfile byte-identical |
| edge_remote_import_resolves_from_lock_and_cache_offline | Remote install populates lock + content cache; removing project `modules/` and stopping the server still allows `rb run` `import Foo` to resolve from lock + cache and run offline |
| edge_manifest_url_checksum_mismatch_is_refused_before_caching | `manifest_url`/`manifest_sha256` path: a manifest checksum mismatch is a named integrity error, fetches no artifact, and caches neither manifest nor artifact |
| edge_cached_manifest_is_reverified_against_each_entry_pin | A shared cached manifest is re-verified against each index entry's `manifest_sha256`; a mismatch on a second entry is refused before its artifact fetch or hydration |
| edge_inline_manifest_is_accepted_and_hydrated | Inline `manifest` record field is accepted and hydrated beside the installed module |
| edge_inline_manifest_checksum_mismatch_is_refused_before_caching | Inline `manifest` paired with a wrong `manifest_sha256` is refused as a named integrity error before artifact fetch or cache write |
| edge_offline_manifest_without_index_pin_is_refused_when_tampered | Offline content-cache manifest tampered when the index omits `manifest_sha256` breaks the cache directory's `module_digest` content address and is refused as a named integrity error |
| edge_index_path_traversal_is_refused | Index entry `path: "../escape.rb"` is refused as an unsafe module path with no lock/modules written |
| edge_index_noncanonical_module_path_is_refused | Index entry paths `redblue.manifest`, `x.rb`, `src/lexer.rs`, `.git/config`, and `modules/Bar/1.0.0/Foo.rb` are refused as unsafe module paths without touching the project manifest or writing lock/modules |
| edge_offline_tampered_cached_manifest_is_refused | Offline fallback to a content-cache manifest whose bytes fail `manifest_sha256` is refused with a named integrity error instead of accepting tampered dependencies |
| edge_runtime_import_honours_install_cache_option | `rb install --cache <custom>` persists `redblue.cache`; after removing project `modules/`, a runtime `import` with no cache env resolves from `<custom>` and runs |
| edge_versions_object_index_is_resolved | `versions` as a JSON object keyed by version resolves and writes the expected lock/module |
| edge_oversize_artifact_is_refused_by_declared_length | Artifact with declared `Content-Length` above `MAX_ARTIFACT_BYTES` is refused as a named size-limit error with no cache/lock/modules |
| edge_oversize_index_is_refused_by_declared_length | Index with declared `Content-Length` above `MAX_INDEX_BYTES` is refused as a named size-limit error with no cache/lock |
| edge_capability_valid_and_invalid_ids | `RemoteRegistry::capability` returns `Some` for a valid id, `None` for 404, and names invalid/empty/traversing ids without network requests |

Test requirements matrix (AGENTS.md §3.2): empty covered by `edge_empty_index_is_refused`, `edge_empty_index_body_is_a_named_json_error`, and invalid/empty capability id; boundary/out-of-bounds covered by 404, truncated-body, and declared-Content-Length oversize index/artifact paths; malformed input covered by the JSON error test, traversing module path, and traversing capability id; integrity/type mismatch covered by manifest, index, and lock checksum mismatches; duplicate/missing cache keys covered by offline miss and cache layout tests; resource bounds covered by `MAX_INDEX_BYTES`/`MAX_ARTIFACT_BYTES` rejection tests; Unicode/float boundaries N/A for the HTTP/JSON/package registry surface; failure-assertion requirement covered by the 25 tests above (including the inline-manifest and versions-object acceptance paths alongside their refusal siblings).

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass (0 warnings) |
| cargo test --lib | 1004 passed, 0 failed, 0 ignored |
| cargo test --test manifest_test | 110 passed, 0 failed, 0 ignored |
| cargo test --test package_cli_test | 33 passed, 0 failed, 0 ignored |
| cargo test --test remote_registry_test | 25 passed, 0 failed, 0 ignored |
| cargo test (full gate) | not run locally per AGENTS local execution discipline; dispatcher/CI runs the full suite |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-205" | PREFLIGHT CLEAN (preflight skips heavy build/test sections; full gate run by dispatcher) |

## Invariants touched
- None of the language, extension, statement/grammar, `Value`, `Error` variant, or existing-test invariants changed.
- Existing package CLI behavior and cache layout remain unchanged for local directory registries; remote registries add the same lockfile/content-cache hydration path when `--registry` is an `http://`/`https://` URL and fall back to a verified cache path at runtime for `import`.

## Known gaps / follow-ups
- Registry artifacts are treated as raw module bytes (matching the existing package cache layout); `.tar.zst` archive extraction is not implemented because no archive/decompression dependency is present in the crate.
- Capability manifests (`capabilities/<concept_id>.json`) are exposed by `RemoteRegistry::capability` but no CLI command consumes them yet.
- Full suite execution is intentionally left to CI/dispatcher per repository local speed discipline.
