# Phase 130 — Correct docs/BYTECODE.md's stale format version and its claim that nothing runs a `.rbc`

## What changed

| File | Lines | What |
|---|---|---|
| `docs/BYTECODE.md` | +4 −4 | Opening states format version 6 (was 4); Stage S1a/S1b prose now says `rb vm file.rbc` runs bytecode |
| `tests/bytecode_docs_test.rs` | +428 | New integration tests that read the normative document and compare it with `redblue::bytecode::FORMAT_VERSION`, plus companion-doc guards; the version reader requires the closing `.**`, rejects a second contradictory marker, rejects any `format version` statement before the opening marker, negative cases build the current marker from `FORMAT_VERSION`, and the stale-claim guard strips Markdown emphasis/backticks and folds case so `Nothing *runs* a \`.rbc\`` cannot slip through |
| `src/bytecode/mod.rs` | +6 −6 | Module docs no longer claim nothing runs a `.rbc` |
| `NATIVE.md` | +3 −4 | Removed the obsolete review note that still called the corrected version-4 opening stale |
| `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` | +6 −6 | F-109-01 marked resolved by phase-130; the four open documentation-consistency rows (`F-122-01`, `F-115-01/02/04`) are retargeted from the completed Phase 130 to remediation Phase 180 |
| `phases/phase-130/FINDINGS.md` | new | Records the four open documentation-consistency rows and their reproductions, now targeted at Phase 180 so a finished phase does not orphan them |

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
| `edge_version_marker_with_trailing_garbage_is_rejected` | malformed input: `6beta.**` after the digits is rejected by naming the required `.**` closer |
| `edge_version_marker_without_closing_emphasis_is_rejected` | malformed input: a version marker with no closing `.**` is rejected |
| `edge_version_marker_closer_allows_following_prose` | boundary: prose after the exact `.**` closer is still accepted |
| `edge_nothing_runs_claim_is_rejected` | doctored copies with the literal `Nothing runs a .rbc` (plain and backticked) |
| `edge_italicized_nothing_runs_claim_is_rejected` | the historical `Nothing *runs* a \`.rbc\` yet` spelling, which is not a literal substring of the plain or backticked forms, is rejected after markup normalization |
| `edge_italicized_companion_claim_is_rejected` | the same italicized claim in a companion document is rejected |
| `edge_native_study_does_not_repeat_the_stale_version` | whitespace-normalized stale copy in `NATIVE.md` claiming the opening still says version 4 is rejected, and the current `FORMAT_VERSION` is required |
| `edge_future_documented_version_is_rejected` | boundary: `FORMAT_VERSION + 1`, a version this build does not know, is rejected |
| `edge_zero_documented_version_is_rejected` | boundary: version `0` is rejected |
| `edge_stale_version_before_the_marker_is_rejected` | malformed input: a plain `Format version: 4` line before the opening marker is rejected, not silently outvoted by the later marker |
| `edge_plain_version_line_before_the_marker_is_rejected` | malformed input: prose naming an older `format version` before the marker is rejected |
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
| `cargo test --test bytecode_docs_test` | 21 passed, 0 failed |
| `cargo test --lib` | 734 passed, 0 failed, 0 ignored (fresh run on this tree; tail: `test result: ok. 734 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 7.54s`). Reconciled: the round-1 report's 724 was measured at the original phase-130 commit `8434e03`, before phases 131–134 landed; the resumed tree now includes those later phases' lib tests, so 734 is the count for the tree this report ships. |
| `cargo test --lib native_study` | 6 passed, 728 filtered, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-130` | diff-based checks pass on the full phase delta against the recorded base `7dcee0e`: must_touch `docs/`, test quota 21 rust / 0 redblue, 17 edge, 14 failure-asserting; the round-3 delta against `HEAD` also passes (7 rust, 7 edge, 6 failure-asserting). Preflight's report-honesty line under-claims (21 vs 3521) only because it reads a stale `/tmp/test.log` from an earlier full run while preflight skips the build; the full gate measures the real total. |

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

- Four documentation-consistency rows are still `[OPEN]`: `F-115-01` (`SPEC.md` record-literal spelling), `F-115-02` (`isnt`), `F-115-04` (`&&`/`||`), and `F-122-01` (stale roadmap citations). They are not in this phase's manifest (which covers only `F-109-01`), but leaving them assigned to the now-complete Phase 130 would orphan them. The ledger now retargets all four to live remediation **Phase 180** (Documentation Drift, Parameter Order & Standard Library Consistency Normalization), and `phases/phase-130/FINDINGS.md` keeps their reproductions for that phase.
- `src/bytecode/mod.rs` carried the same stale "Nothing *runs* a `.rbc` yet" claim, so it was corrected in the same change rather than left for a later phase. `docs/BOOTSTRAP.md` and `README.md` already agreed; `document_companions_agree_the_vm_runs_bytecode` now guards them too.
