# Phase 122 — Findings

## F-122-01 — Stale roadmap citations in `NATIVE.md` and `src/bytecode/format.rs`

**Location:** `NATIVE.md:286-287`, `src/bytecode/format.rs:755-756`

**Symptom:** `cargo test --test bytecode_test native_study_records_a_recommendation_and_the_components_it_cites`
fails before this phase's documentation change. The test cites
`docs/FUTURE_ROADMAP_AND_DEFERRED.md:119` for the Rust row and `:122` for the
LuaJIT row, but unrelated roadmap commits (`4d1a4f2`, and later the Phase
127–130 alignment commits) inserted 27 lines above the performance table, so
the rows now live at `:139` and `:142`. The cited lines no longer contain the
symbols the test expects.

**Reproduction:**

```bash
grep -n "FUTURE_ROADMAP_AND_DEFERRED" src/bytecode/format.rs NATIVE.md
sed -n '139p;142p' docs/FUTURE_ROADMAP_AND_DEFERRED.md
```

**Scope decision:** This drift is not caused by Phase 122 and is not part of
its concern. Only the two-line coordinate correction is applied so the full
suite can run; the prose and behaviour are untouched. Recorded in
`docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` as `F-122-01` for the owner phase to
verify.
