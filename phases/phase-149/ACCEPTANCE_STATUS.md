# Phase 149 — Acceptance status

**Status:** the authoritative 8-byte acceptance is **MET**. The phase's original
NaN-boxing goal is **NOT delivered** and is re-scoped to the deferred Phase 149b.

**Date:** 2026-12-06 (round-4 review remediation).

This file records the state of the tree against the authoritative acceptance in
`rbops/phases.json`. It does **not** amend, supersede, relax, or waive that
text; it reports that the tree now satisfies the 8-byte criterion and states
plainly what it does not do.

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
`Text(String)`, `List(Shared<Vec<Value>>)`, `Object(Box<ObjectValue>)`,
`Function(Box<FunctionValue>)`, `Date`, `Duration`, `Decimal`, …). Because the
handle is a single shared pointer, `size_of::<Value>()` is the width of a
pointer — **8 bytes on the 64-bit targets** — and every payload is reached
through that pointer. The handle is an `Arc`, so cloning a value on read is a
refcount increment with no heap allocation; the writers (`append`, `set_field`)
use `Arc::make_mut` before mutating, so copy-on-write semantics are preserved.

The tag (the kind) lives in the shared `ValueKind` discriminant, so the
float/int/bool/nil/heap-tag roundtrips are lossless: the variants are real enum
variants, not bit-patterns with reserved values, so `0.0`, `-0.0`, `NaN`,
booleans, `nothing` and heap values all keep their identity. In particular the
two zeroes compare equal and a `NaN` still differs from itself, as IEEE-754 and
the language require.

## Acceptance evidence

- `size_of::<Value>() == 8` is pinned by
  `tests/phase_149_value_size_test.rs::edge_value_is_one_machine_word`
  (equality, not an upper bound), and by a compile-time `const` assertion.
- `edge_function_value_stays_a_pointer_in_the_enum` asserts that `Value` is
  exactly one pointer and that the wide variant data lives in `ValueKind` behind
  it, so the test fails if a payload is inlined back into the handle.
- `tests/phase_149_allocation_test.rs` pins the real allocation behaviour:
  reading/cloning a scalar touches the allocator zero times, while constructing
  one allocates its `Arc<ValueKind>`.
- The differential suite and the layout semantics tests pass unchanged:
  equality, display, `type_name`, truthiness, copy-on-write lists/records/
  objects, and the wrong-kind error paths.

## Scope correction: this is not NaN boxing

The phase title and the original roadmap entry named **IEEE-754 NaN boxing**,
which would pack primitives into a `u64` and eliminate pointer dereferences and
per-scalar allocation. The shipped design is a one-word *handle*, not NaN
boxing: every scalar (`Number`, `YesNo`, `Nothing`) is still heap-allocated in
an `Arc<ValueKind>` and read through a pointer. The original
"eliminates pointer dereferences for primitives" and "25%–40% speedup" claims
are therefore withdrawn, not moved to a new name.

Stable Rust cannot express an 8-byte enum with an inline `f64` variant: `f64`
has no niche, so a discriminant is required as soon as there is more than one
variant. Holding the whole enum behind a single shared pointer
(`Arc<ValueKind>`) reaches the 8-byte word without unsafe code, but it does not
inline primitives. That is why the phase is re-scoped to layout compression
only, and why the manual quiet-NaN `struct Value(u64)` (or another
allocation-free scalar representation) remains the open Phase 149b goal in
ledger finding `F-149-01` (`[OPEN]`).

The earlier 16-byte landing boxed individual payloads but kept a top-level
discriminant. Wrapping the whole enum in one pointer removes that discriminant
from the stack word, which is what takes the size from 16 to 8. The handle is an
`Arc` rather than a `Box` so a value read is a refcount clone, not a heap copy.
