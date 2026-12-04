# Phase 130 — Correct docs/BYTECODE.md's stale format version and its claim that nothing runs a `.rbc`

## What changed

| File | Lines | What |
|---|---|---|
| `docs/BYTECODE.md` | +4 −4 | Opening states format version 6 (was 4); Stage S1a/S1b prose now says `rb vm file.rbc` runs bytecode |
| `tests/bytecode_docs_test.rs` | +295 | New integration tests that read the normative document and compare it with `redblue::bytecode::FORMAT_VERSION`, plus companion-doc guards; the version reader rejects a second contradictory marker |
| `src/bytecode/mod.rs` | +6 −6 | Module docs no longer claim nothing runs a `.rbc` |
| `NATIVE.md` | +3 −4 | Removed the obsolete review note that still called the corrected version-4 opening stale |
| `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` | +1 −1 | F-109-01 marked resolved by phase-130 |

The finding reproduces on the pre-change tree: `git show origin/main:docs/BYTECODE.md` opens with `**Format version: 4.**` and says `Nothing runs a .rbc yet`, while `src/bytecode/format.rs:81` declares `FORMAT_VERSION = 6` and `rb vm` is implemented. The changed document opens with version 6 and names `rb vm`.

The two real citations in `NATIVE.md`/`src/bytecode/format.rs` (`docs/BYTECODE.md:22` and `docs/BYTECODE.md:56`) still resolve to the same lines: the edit kept the document's line count unchanged, and `cargo test --lib native_study` passes.

`docs/BOOTSTRAP.md` (line 14) and `README.md` (line 556) already agree that `rb vm` runs `.rbc` and that the format is v6, so neither needed a change. `NATIVE.md` had a review note still asserting the opening said version 4; that obsolete sentence is corrected in the same change.

## Tests added

| Test | Edge class covered |
|---|---|
| `documented_format_version_matches_the_encoder` | happy path: document version == `FORMAT_VERSION` |
| `document_names_the_bytecode_vm_as_implemented` | asserts `rb vm file.rbc` and `**S1b** implements` are documented |
| `edge_stale_documented_version_is_rejected` | doctored copy that says version 4 must be rejected |
| `edge_missing_or_malformed_version_is_rejected` | empty document, missing marker, empty number, non-numeric version |
| `edge_nothing_runs_claim_is_rejected` | doctored copies with the literal `Nothing runs a .rbc` (plain and backticked) |
| `edge_native_study_does_not_repeat_the_stale_version` | stale copy in `NATIVE.md` claiming the opening still says version 4 is rejected |
| `edge_future_documented_version_is_rejected` | boundary: `FORMAT_VERSION + 1`, a version this build does not know, is rejected |
| `edge_zero_documented_version_is_rejected` | boundary: version `0` is rejected |
| `edge_second_stale_version_marker_is_rejected` | malformed input: a second `**Format version: 4.**` after the current opening is rejected |
| `document_states_its_version_once` | singleton: the real document carries exactly one version marker |
| `edge_repeated_current_version_marker_is_accepted` | duplicate keys: repeating the current version is not rejected as drift |
| `document_companions_agree_the_vm_runs_bytecode` | cross-document: `docs/BOOTSTRAP.md` links the normative doc and `README.md` names `format v6` |
| `edge_companion_docs_repeating_the_stale_claim_are_rejected` | malformed input: a companion document repeating `Nothing runs a .rbc` is rejected |
| `edge_companion_docs_missing_the_vm_are_rejected` | malformed input: a companion document that never names `rb vm` is rejected |

## Gates

| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass (clean) |
| `cargo test --test bytecode_docs_test` | 14 passed, 0 failed |
| `cargo test --lib` | 724 passed, 0 failed, 0 ignored |
| `cargo test --lib native_study` | 6 passed, 718 filtered, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-130` | diff-based checks pass: must_touch `tests/`, test quota 14 rust, 10 edge, 8 failure-asserting. Preflight's report-honesty line has no build log to compare because preflight skips the build; the full gate measures it. |

The full `cargo test --all-targets` was not run locally per the dispatcher's budget instruction; the dispatcher runs the full `verify.sh` gate immediately after this phase stops.

## Invariants touched

- None. `FORMAT_VERSION` stays 6; no language surface changes.

## Test requirement matrix

| Row | Status |
|---|---|
| empty | Covered: `edge_missing_or_malformed_version_is_rejected` includes the empty document. |
| singleton | Covered: `document_states_its_version_once` requires exactly one version marker. |
| boundary | N/A: no numeric boundary in a `u16` version declaration. |
| out_of_bounds | N/A: no indexing or collection access. |
| type_mismatch | Covered: non-numeric version (`six`) is rejected by the malformed-input test. |
| numeric_boundary | N/A: version validity is equality with `FORMAT_VERSION`, not a range. |
| unicode | N/A: ASCII-only version marker; no user text is parsed. |
| nesting_recursion | N/A: no recursive structure is read. |
| duplicate_missing_keys | Covered: a missing version marker is rejected, a repeated *current* marker is accepted, and a repeated *stale* marker is rejected. |
| malformed_input | Covered: missing marker, empty number and non-numeric version are rejected; companion docs repeating the stale claim or omitting `rb vm` are rejected. |
| resource_limit | N/A: the document is read once and bounded by the repository file. |

## Known gaps / follow-ups

- None. `src/bytecode/mod.rs` carried the same stale "Nothing *runs* a `.rbc` yet" claim, so it was corrected in the same change rather than left for a later phase. `docs/BOOTSTRAP.md` and `README.md` already agreed; `document_companions_agree_the_vm_runs_bytecode` now guards them too.
