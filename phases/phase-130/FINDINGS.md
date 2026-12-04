# Phase 130 — Out-of-scope findings retargeted to Phase 180

Phase 130's manifest scope is the `docs/BYTECODE.md` format-version and
stale-claim correction (`F-109-01`). The four documentation-consistency rows
below are still `[OPEN]` and none of them is in this phase's manifest. Because
Phase 130 is now complete, leaving them assigned to it would orphan them, so the
ledger retargets each row to the live documentation-consistency remediation
phase, **Phase 180** (Documentation Drift, Parameter Order & Standard Library
Consistency Normalization). Each row below keeps its reproduction so Phase 180
can verify the defect before fixing it.

## F-122-01 — Stale roadmap citations in `NATIVE.md` and `src/bytecode/format.rs`

- **Location:** `NATIVE.md:286-287`, `src/bytecode/format.rs:755-756`
- **Reproduction:**
  ```bash
  grep -n "FUTURE_ROADMAP_AND_DEFERRED" NATIVE.md src/bytecode/format.rs
  sed -n '139p;142p' docs/FUTURE_ROADMAP_AND_DEFERRED.md
  ```
- **Scope decision:** Phase 122 already corrected the coordinates from 119/122
  to 139/142 so the suite could run. The row stays `[OPEN]` for its owner to
  verify or supersede that correction; no further change is made here.

## F-115-01 — `SPEC.md` still shows the `record { … }` literal spelling

- **Location:** `SPEC.md:112`
- **Reproduction:**
  ```bash
  grep -n "record {" SPEC.md
  printf 'set person to record {\n  name: "Ada"\n}\nsay person\n' >/tmp/record.rb
  cargo run --quiet --bin rb -- run /tmp/record.rb
  ```
- **Symptom:** the parser rejects the leading `record` word with
  `AnalyzerError: Unknown variable 'record'`.
- **Scope decision:** correcting `SPEC.md` shifts every `doc_blocks_*` key for
  that document; it is documentation-consistency work, not the bytecode-document
  correction this phase owns.

## F-115-02 — `docs/GRAMMAR.md` lists `isnt`, but the parser has no arm for it

- **Location:** `docs/GRAMMAR.md:126-127`
- **Reproduction:**
  ```bash
  grep -n "isnt" docs/GRAMMAR.md
  printf 'say 1 isnt 2\n' >/tmp/isnt.rb
  cargo run --quiet --bin rb -- run /tmp/isnt.rb
  ```
- **Symptom:** `AnalyzerError: Unknown variable 'isnt'`.
- **Scope decision:** `docs/GRAMMAR.md` already carries a structured partial
  Not Implemented note and a refused conformance sample; changing the grammar
  belongs to the documentation-consistency owner.

## F-115-04 — `docs/GRAMMAR.md` lists `&&` and `||`, but the lexer reads neither

- **Location:** `docs/GRAMMAR.md:134-137`
- **Reproduction:**
  ```bash
  grep -nE '&&|\|\|' docs/GRAMMAR.md
  printf 'say yes && no\n' >/tmp/and.rb
  cargo run --quiet --bin rb -- run /tmp/and.rb
  ```
- **Symptom:** `say yes && no` and `say yes || no` are refused.
- **Scope decision:** both spellings already carry structured partial Not
  Implemented notes and refused conformance samples; changing the lexer or the
  grammar belongs to the documentation-consistency owner.
