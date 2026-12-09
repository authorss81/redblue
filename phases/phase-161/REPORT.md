# Phase 161 — Content-Addressed Lockfile Integrity Verification

The repository already names its manifest and lockfile `redblue.manifest` and
`redblue.lock` (see `src/manifest.rs`); those names are kept rather than renamed
to `rb.toml` / `rb.lock`, which would be an unrelated language-surface change.
The finding is about the *content* of the lock, not its filename.

## Reproduced wrong output
Before the change, a module tampered after it was locked ran with no error:

```
$ cd target/tmp/repro161
$ ../../debug/rb run main.rb
1
$ cat redblue.lock
# redblue.lock — what this program's dependencies resolved to.
# Written by rb. A re-resolve rewrites these bytes unchanged.
module Fixture 1.0.0 modules/Fixture/1.0.0/Fixture.rb
$ printf 'set VALUE to 999\n' > modules/Fixture/1.0.0/Fixture.rb
$ ../../debug/rb run main.rb
999                     # the lock recorded no digest, so the changed bytes ran
```

The lockfile pinned only a name, a version and a path, so `check_lockfile` only
noticed a version change, never a content change. That is the finding:
`src/manifest.rs` parsed manifests and lockfiles without content-addressed
SHA-256 verification.

## What changed
| File | Lines | What |
|---|---|---|
| src/manifest.rs | +348 −25 | lockfile lines gain an optional `sha256:<hex>` content digest; `ResolvedModule` / `LockedModule` carry it; the digest covers the module's `.rb` and, when it publishes one, its `redblue.manifest` (the file that chooses the dependency graph it brings); `Registry::module_contents` (default `None`, `DirRegistry` reads the file) lets the resolver address bytes; `Resolution::lockfile` writes the digest; `parse_lockfile` validates the path and lowercase digest; `check_lockfile` refuses a path that disagrees with the resolution, an integrity mismatch naming the module, a lock digest that cannot be verified, a digest-stripped line the resolve can address, and a resolved module whose entire line the lock omits. Two library tests cover the unverifiable-digest arm and the empty-path diagnosis. |
| tests/manifest_test.rs | +497 −0 | eleven new integration tests covering missing lockfile, tampered bytes, a tampered module manifest, a deleted lock line, corrupted digest, path traversal, path disagreement, a stripped digest, malformed digest, an empty module and a legacy four-field round trip; the existing round-trip literal now carries the two digests |

`content_digest` is public and uses the crate's existing `sha2` + `hex`
dependencies, matching the `sha256:<hex>` convention in `src/upgrade.rs`. A
lockfile written before digests existed (four fields) still parses, so an old
file is read and diagnosed rather than rejected as malformed. A resolve that can
compute the module's own address refuses a line that omits it, because accepting
that line would let deleting the digest disable the integrity check. The address
is over the module's `.rb` and its `redblue.manifest` together, because that
manifest chooses which dependencies the module brings: pinning the code alone
would let an edited manifest inject or re-point a dependency while the code
still verified. A lockfile must also record every module the resolution finds,
so deleting a whole `module ...` line is refused exactly like deleting its
digest field rather than re-blessed as a new dependency. The way out is the same
as every other stale lock: delete `redblue.lock` and re-resolve against the
bytes on disk.

## Tests added
| Test | Edge class covered |
|---|---|
| edge_tampered_module_contents_are_refused_by_the_lock | resource/state integrity; asserts a failure |
| edge_a_missing_lockfile_resolves_and_writes_its_content_digest | empty/missing state; deterministic re-resolve |
| edge_a_corrupted_digest_is_refused_as_an_integrity_mismatch | malformed-but-well-formed digest; asserts a failure |
| edge_a_lockfile_path_that_escapes_the_root_is_refused | out_of_bounds / path traversal (`..`, absolute); asserts a failure |
| edge_a_lockfile_path_that_disagrees_with_the_resolution_is_refused | well-formed relative path that names another file; asserts a failure |
| edge_a_lock_with_its_digest_stripped_is_refused | a lock line stripped of the address the resolve can compute; asserts a failure |
| edge_a_malformed_digest_is_refused_by_line | malformed input (`sha256:nothex`, short, `md5:`, uppercase hex); asserts a failure |
| edge_an_empty_module_file_is_still_content_addressed | empty file; asserts a failure after growth |
| edge_a_tampered_module_manifest_is_refused_by_the_lock | a module manifest edited to inject a dependency after locking; asserts a failure |
| edge_a_deleted_lockfile_line_is_refused_for_a_resolved_module | an entire module line removed from a non-empty lock; asserts a failure |
| the_legacy_four_field_lockfile_round_trips_without_a_digest | genuine four-field legacy line from a registry with no bytes to address |
| a_lock_digest_that_cannot_be_verified_is_refused (library) | a lock digest with a registry that cannot return the module bytes; asserts a failure |
| an_empty_lockfile_path_is_refused_as_missing_not_escaping (library) | empty path diagnosed as missing rather than escaping |

## Edge-case matrix
| Row | Covered / N/A |
|---|---|
| empty | covered — `edge_an_empty_module_file_is_still_content_addressed` pins the digest of zero bytes |
| singleton | covered — every fixture resolves exactly one module; `edge_a_missing_lockfile...` asserts the single line |
| boundary | covered — a genuine four-field line round-trips while a digest-stripped lock and a five-field lock are both verified/refused |
| out_of_bounds | covered — `edge_a_lockfile_path_that_escapes_the_root_is_refused` (`..`, absolute) |
| type_mismatch | N/A — the lockfile is line-oriented text; a non-digest token is the malformed-input row |
| numeric_boundary | N/A — no arithmetic in the digest path; SHA-256 is byte-exact |
| unicode | N/A — lockfile paths/names are module identifiers and registry paths, not free text |
| nesting_recursion | N/A — a digest is a flat 32-byte value; the existing resolution depth limits still apply |
| duplicate_missing_keys | covered — missing lockfile and missing field are refused/handled; duplicate module pins already conflict in the resolver |
| malformed_input | covered — `edge_a_malformed_digest_is_refused_by_line` and existing `edge_a_malformed_lockfile_is_refused_by_line` |
| resource_limit | N/A — hashing one module file is bounded by that file; the existing `MAX_RESOLUTION_STEPS` / `MAX_RESOLUTION_DEPTH` guards are unchanged |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 819 passed, 0 failed |
| cargo test --test manifest_test | 110 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-161 | PREFLIGHT CLEAN (diff-based checks; no build) |

The full `cargo test --all-targets` was intentionally not run locally: the
dispatcher's `verify.sh` runs it immediately after this phase stops. The touched
suite (`manifest_test`) and the library suite both pass; no all-targets row is
claimed above.

## Invariants touched
- None of the language surface. The lockfile grammar gains an optional trailing
  `sha256:<hex>` field; a four-field lockfile remains parseable, but a resolve
  that can compute the module's digest refuses a digest-less line rather than
  re-blessing it, so deleting the digest cannot disable verification. The
  address covers the module manifest as well as its code, and a non-empty lock
  must name every resolved module, so neither editing a module's dependency
  manifest nor deleting its whole lock line can re-bless a changed graph.

## Known gaps / follow-ups
- The physical global immutable cache directory (`~/.rb/cache/<hash>`) described
  in `docs/FUTURE_ROADMAP_AND_DEFERRED.md` is not materialised here; this phase
  makes the digest the content address in `redblue.lock` and verifies it, which
  is the hermetic/verification half. A persistent cache store is a separate
  concern and would need its own phase.
