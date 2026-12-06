# Phase 149 — Findings

## Status: phase COMPLETE (acceptance met)

The authoritative acceptance asks for an 8-byte `Value` with lossless
float/int/bool/nil/heap-tag roundtrips. The tree now satisfies it:
`size_of::<Value>() == 8`, pinned by an equality assertion in
`tests/phase_149_value_size_test.rs`.

## Landed

- `Value` is a one-word handle over the shared variant:
  `pub struct Value(Arc<ValueKind>)`. The enum keeps its variants and payloads;
  only its location moves behind the handle, and cloning the handle is a
  refcount increment with no heap allocation.
- `size_of::<Value>()` is 8 bytes (one pointer) on 64-bit targets, down from
  112 on the unmodified tree and from 16 at the intermediate payload-boxing
  landing.
- The tag is the shared enum's discriminant, so every kind roundtrips losslessly:
  `0.0 == -0.0`, `NaN != NaN`, booleans, `nothing` and heap values keep their
  identity and comparison behaviour.
- The bytecode is untouched: this is a value representation change, not a codegen
  change. Compiled programs decode to the same instructions and produce the same
  answers; the differential suite is unchanged.

## Follow-ups resolved

- The `phase-149b` / `F-149-01` manual-tag work is **superseded**: the one-word
  handle reaches the same 8-byte acceptance without unsafe code. The ledger row
  and roadmap entry are marked resolved rather than left open.
- `src/repl/weight.rs` now charges the boxed `Date` and `Duration` payloads
  their real widths (`size_of::<chrono::NaiveDateTime>()` and
  `size_of::<chrono::TimeDelta>()`) instead of zero.
