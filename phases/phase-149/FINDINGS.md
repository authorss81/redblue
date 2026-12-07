# Phase 149 — Findings

## Status: 8-byte acceptance MET; NaN boxing re-scoped to Phase 149b

The authoritative acceptance asks for an 8-byte `Value` with lossless
float/int/bool/nil/heap-tag roundtrips. The tree satisfies it:
`size_of::<Value>() == 8`, pinned by an equality assertion in
`tests/phase_149_value_size_test.rs`.

The phase's original goal named IEEE-754 NaN boxing, and that goal is **not**
delivered. This file records the difference rather than renaming the goal.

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
- `set x.field to ...` now writes records **and** objects through one
  `Value::set_field` helper, so a field write to a `ValueKind::Object` (such as
  a `path` or `matrix` value) is no longer silently dropped by the tree-walker.
- The bytecode is untouched: this is a value representation change, not a codegen
  change. Compiled programs decode to the same instructions and produce the same
  answers; the differential suite is unchanged.

## Not landed — deferred, not superseded

- **NaN boxing / inline primitives.** Every scalar, including `Number`,
  `YesNo` and `Nothing`, still allocates an `Arc<ValueKind>` on construction and
  is read through a pointer. The original "eliminates pointer dereferences for
  primitives" benefit is absent.
- `tests/phase_149_allocation_test.rs` pins both facts: reading/cloning a scalar
  does not allocate, while constructing one does.
- The manual quiet-NaN `struct Value(u64)` remains the open Phase 149b goal.
  Ledger finding `F-149-01` is `[OPEN]`, not `[RESOLVED]`, and the roadmap entry
  says the same.

## Follow-ups resolved

- `src/repl/weight.rs` now charges the boxed `Date` and `Duration` payloads
  their real widths (`size_of::<chrono::NaiveDateTime>()` and
  `size_of::<chrono::TimeDelta>()`) instead of zero.
- The `lru_cache` attach path reads the method through a shared borrow, so
  observing it no longer `Arc::make_mut`s the handle into a clone.
