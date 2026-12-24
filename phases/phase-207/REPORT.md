# Phase 207 — Add Package Supply-Chain Security: Advisories/Audit, Typosquat Guard, Signed Provenance and Per-Package Capabilities

## What changed
| File | Lines | What |
|---|---|---|
| Cargo.toml | +2 −0 | Add pure-Rust `ed25519-dalek` verifier for provenance; keep `openssl` as a test-only signing fixture dev-dependency |
| Cargo.lock | +159 −2 | Lock `ed25519-dalek` and its pure-Rust dependency graph |
| src/lib.rs | +3 −1 | Register `audit` as a package subcommand |
| src/capability.rs | +250 −10 | Package capability scopes with an allocation-free ambient fast path, bitmask scope storage, function package capture, fail-closed guard invalidation on reset, `PermissionError:` diagnostics and per-call package checks |
| src/value.rs | +11 −0 | Capture the declaring package's capability declaration on `FunctionValue` |
| src/manifest.rs | +177 −5 | Parse and validate `capabilities` manifest declarations; expose `program_package`/`module_package`/`declared_module_package`; fail closed when a malformed manifest declared capabilities |
| src/interpreter.rs | +22 −2 | Enter package scopes for program execution, file modules and declared modules; scoped function calls with static ambient capability slice |
| src/bytecode/vm.rs | +24 −2 | Enter package scopes for bytecode program/file/declared-module execution and scoped function-call frames; optional ambient fast-path guard |
| src/bundle.rs | +26 −0 | Refuse to bundle a module whose manifest declares capabilities |
| src/package.rs | +660 −8 | Implement `rb audit` advisory parsing/checks with labelled malformed version/affected/typed-field refusals, case-insensitive exact-name typosquat allow check, remote sparse-index typo probing, and wire into `install`/`add`/`publish` |
| src/registry.rs | +690 −6 | Require and verify Ed25519 signed provenance on remote index entries before fetching/caching; require a signed manifest digest pin for both inline manifests and `manifest_url`; canonical package name preserved for provenance verification/caching and pure-Rust verification |
| docs/PERFORMANCE_HISTORY.md | +30 −0 | Record same-machine Phase 207 capability fast-path benchmark and invariant |
| tests/remote_registry_test.rs | +579 −31 | Provenance signing fixture, provenance refusal tests, remote typosquat test, top-level `type` regression, untrusted-key/manifest-url provenance edges and unpinned manifest refusals |
| tests/package_security_test.rs | +387 −0 | Audit, advisory, typosquat and per-package capability CLI tests |
| tests/manifest_test.rs | +107 −0 | Malformed-capability manifest refusal and declared-module capability tests on both engines |
| tests/bundle_test.rs | +54 −0 | Bundle refusal test for capability-declaring module manifests |

## Tests added

### tests/package_security_test.rs
| Test | Edge class covered |
|---|---|
| edge_audit_empty_lockfile_passes_and_missing_advisory_index_is_refused | empty lockfile, missing advisory index, explicit missing file |
| edge_audit_reports_yanked_and_cve_versions_and_passes_clean_index | yanked version, CVE advisory, clean advisory index for another version |
| edge_typosquat_install_and_publish_refuse_one_character_typo_unless_allowed | one-character typo, named suggestion, `--allow-unofficial` override, verified name passes |
| edge_package_capabilities_enforced_undeclared_and_declared_granted | undeclared write/net capabilities, catchable `PermissionError`, declared+granted capability, unknown capability name |
| edge_module_declared_capabilities_are_enforced_per_package | package-scoped module capabilities enforced per package |

### tests/remote_registry_test.rs
| Test | Edge class covered |
|---|---|
| edge_unsigned_registry_entry_is_refused_before_caching | missing provenance signature, refusal before cache write |
| edge_invalid_provenance_signature_is_refused_before_caching | invalid Ed25519 signature, refusal before cache write |
| edge_mixed_case_package_installs_through_differently_cased_request | mixed-case published package verified and installed through a lowercase request using canonical signed name/path |
| edge_remote_typosquat_install_is_refused_against_the_remote_index | one-character remote typo refused via sparse index; exact verified name installs |
| edge_index_entry_top_level_type_is_not_a_provenance_algorithm | index metadata `type` field is not misread as a signature algorithm |
| edge_untrusted_provenance_signing_key_is_refused_before_caching | valid signature from a key outside the trusted set refused before caching |
| edge_signed_manifest_url_tampering_breaks_provenance | rewriting signed `manifest_url` invalidates provenance before any fetch |
| edge_signed_unpinned_manifest_url_is_refused_before_fetch | signed manifest URL without a digest pin refused before fetching artifact or manifest |
| edge_inline_manifest_without_digest_pin_is_refused_before_caching | inline manifest without `manifest_sha256` refused before caching |

### src/capability.rs and src/package.rs unit tests
| Test | Edge class covered |
|---|---|
| edge_enter_function_package_fast_path_skips_ambient_scope_when_stack_empty | empty-stack ambient function call pushes no guard |
| edge_enter_function_package_ambient_shadows_outer_package_scope | ambient function inside package scope shadows the restriction and restores it on drop |
| edge_reset_package_scopes_invalidates_live_guards_fail_closed | nested sandbox reset under a live package guard fails closed, not ambient |
| edge_advisory_malformed_version_and_affected_fields_are_refused | malformed `version` and `affected` text/list/type values produce labelled refusals |
| edge_advisory_non_text_typed_fields_are_refused | non-text `version`, `versions`, `affected_versions`, `range`, `yanked` and `status` fields produce labelled refusals |
| edge_typosquat_exact_name_case_variants_are_not_distance_zero_refusals | case-variant exact package names pass; one-character typo still refused at distance 1 |

### tests/manifest_test.rs
| Test | Edge class covered |
|---|---|
| edge_malformed_manifest_with_declared_capabilities_is_refused_before_an_import_bearing_program_runs | `capabilities none` / unknown capability with malformed manifest and never-taken import refused before running |
| edge_declared_module_honours_the_dependency_manifests_capabilities | declared module functions run under the dependency manifest's capability scope on both engines |

### tests/bundle_test.rs
| Test | Edge class covered |
|---|---|
| edge_bundle_refuses_a_module_whose_manifest_declares_capabilities | bundling a capability-restricted module is refused rather than emitting an unrestricted inline module |

## Test matrix coverage
- empty: covered by empty lockfile audit and empty-but-present manifest paths.
- singleton: covered by single pinned package audit and single module capability isolation.
- boundary: covered by one-character Levenshtein typosquat and exact verified-name pass.
- out_of_bounds: N/A for advisory/capability declarations; existing capability path scope tests remain in `tests/capability_test.rs`.
- type_mismatch: covered by advisory field/version parsing and unknown capability name refusal.
- numeric_boundary: covered by advisory version/range parsing using existing version parser; no new numeric arithmetic surface.
- unicode: N/A for new file/package names and capability names; package-name matching is intentionally ASCII identifier based.
- nesting_recursion: covered by per-package function scope and module-import scope tests; no new recursion.
- duplicate_missing_keys: covered by missing signature/public key provenance refusals and absent advisory index refusal.
- malformed_input: covered by invalid signature, unknown capability, malformed advisory version/range parsing, malformed manifest with declared capabilities, and bundle manifest refusal.
- resource_limit: no new unbounded operation; audit/provenance parse existing bounded JSON and registry size limits.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1010 passed, 0 failed |
| cargo test --test package_security_test | 5 passed, 0 failed |
| cargo test --test remote_registry_test | 33 passed, 0 failed |
| cargo test --test manifest_test | 148 passed, 0 failed |
| cargo test --test bundle_test | 41 passed, 0 failed |
| cargo test --test package_cli_test | 34 passed, 0 failed |
| cargo test --test capability_test | 19 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-207" | test policy pass; report-honesty check sees 0 because preflight skips building/running tests |

## Performance
- Same-machine back-to-back control: 500,000 plain function calls through
  `rb run` (debug build): before 5-run median `2.96 s`, after `2.88 s`
  ($1.028\times$, +2.7% faster), output `500000` unchanged.
- Hardware: Intel(R) Xeon(R) 6975P-C (4 vCPU visible), Linux 7.0.0-1021-aws,
  x86_64, `rustc 1.100.1`. Recorded in `docs/PERFORMANCE_HISTORY.md`.
- Bytecode/codegen untouched by the capability scope change; no `.rbc` bytes
  change.

## Invariants touched
- `redblue.manifest` now accepts an optional `capabilities` line declaring package capabilities; manifests without it keep ambient authority.
- A malformed manifest that declared capabilities is refused before execution rather than silently losing its capability scope; malformed manifests with no capability declaration on import-bearing programs remain reported at the import so existing `try`/`catch` behaviour is preserved.
- Remote registry index entries require valid Ed25519 signed provenance before any artifact or cache write; verification is pure Rust (`ed25519-dalek`) in production. A `manifest_url` or inline manifest is accepted only with a signed `manifest_sha256` digest pin, verified before the manifest is cached or used.
- `rb audit` is now a package subcommand rather than falling through to the file runner.
- Advisory `version`/`affected` fields with malformed values are refused with a labelled error instead of being silently dropped; typosquat exact-name matching is case-insensitive so distance 0 is never reported.

## Known gaps / follow-ups
- Advisory lookup is offline/local (`advisories.json`, per-package files under `advisories/`, or `--advisories`/env), with no remote advisory feed fetch.
- Remote typosquat detection has no list-all endpoint, so it probes one-edit neighbours through the sparse index rather than enumerating the whole registry.
- Bundling a module whose manifest declares capabilities is refused; bundles cannot carry those package capability restrictions.
