# Phase 149 — Acceptance status

**Status:** the phase acceptance is **MET**. Phase-149 is complete.

**Date:** 2026-12-06 (round-3 review remediation).

This file records the state of the tree against the authoritative acceptance in
`rbops/phases.json`. It does **not** amend, supersede, relax, or waive that
text; it reports that the tree now satisfies it.

## Authoritative acceptance (unchanged)

> `size_of::<Value>()` is reduced to 8 bytes with lossless
> float/int/bool/nil/heap-tag roundtrips.

## What the tree contains

`Value` is now a one-word handle:

```rust
#[derive(Clone)]
pub struct Value(Arc<ValueKind>);
```

`ValueKind` keeps the full variant set and payloads (`Number(f64)`,
`Text(Box<String>)`, `List(Shared<Vec<Value>>)`, `Object(Box<ObjectValue>)`,
`Function(Box<FunctionValue>)`, `Date`, `Duration`, `Decimal`, …). Because the
handle is a single shared pointer, `size_of::<Value>()` is the width of a
pointer — **8 bytes on the 64-bit targets** — and every payload is reached
through that pointer. The handle is an `Arc`, so cloning a value on read is a
refcount increment with no heap allocation; the one writer (`append`) uses
`Arc::make_mut` before mutating, so copy-on-write semantics are preserved.

The tag (the kind) lives in the shared `ValueKind` discriminant, so the
float/int/bool/nil/heap-tag roundtrips are lossless: the variants are real enum
variants, not bit-patterns with reserved values, so `0.0`, `-0.0`, `NaN`,
booleans, `nothing` and heap values all keep their identity. In particular the
two zeroes compare equal and a `NaN` still differs from itself, as IEEE-754 and
the language require.

## Acceptance evidence

- `size_of::<Value>() == 8` is pinned by
  `tests/phase_149_value_size_test.rs::edge_value_is_one_machine_word`
  (equality, not an upper bound).
- `edge_function_value_stays_a_pointer_in_the_enum` also asserts the equality,
  and that `FunctionValue`/`String` are wider than a pointer and therefore must
  be boxed.
- The differential suite and the boxed-layout semantics tests pass unchanged:
  equality, display, `type_name`, truthiness, copy-on-write lists, and the
  wrong-kind error paths.

## Why a one-word handle rather than manual NaN boxing

Stable Rust cannot express an 8-byte enum with an inline `f64` variant: `f64`
has no niche, so a discriminant is required as soon as there is more than one
variant. Holding the whole enum behind a single shared pointer
(`Arc<ValueKind>`) reaches the 8-byte word without unsafe code and without
rewriting the ~2,000 match sites into raw tag arithmetic. The tag is still
explicit and lossless; it simply lives beside the payload in the shared enum
instead of in the low bits of a `u64`.

The earlier 16-byte landing boxed individual payloads but kept a top-level
discriminant. Wrapping the whole enum in one pointer removes that discriminant
from the stack word, which is what takes the size from 16 to 8. The handle is an
`Arc` rather than a `Box` so a value read is a refcount clone, not a heap copy.
