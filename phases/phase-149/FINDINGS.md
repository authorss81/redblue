# Phase 149 — Findings

## Landed

- `size_of::<Value>()` is now 16 bytes, down from 112 on the unmodified tree.
  The change is a pure layout change: every payload wider than one word
  (`Text`, `Builtin`, `Function`, `Object`, `Date`, `Duration`, `Decimal`) is
  boxed, and the bytecode is unchanged.

## Deferred: 8-byte NaN boxing

The phase accept text asks for an 8-byte NaN-boxed word. A safe Rust enum
cannot be 8 bytes while it still has an `f64` variant: `f64` has no niche, so a
discriminant is required as soon as there is more than one variant, which makes
16 bytes the floor. Reaching 8 needs:

1. `struct Value(u64)` with quiet-NaN payload tags for non-number variants, and
   a canonical boxing rule for real `NaN` values.
2. Replacing every `Value::Variant(..)` pattern (about 2,000 occurrences across
   `src/` and `tests/`) with tag tests and unboxing helpers.
3. Auditing `PartialEq`, `Display`, hashing, the REPL weight walk and both VMs
   for the new accessor shape.

That is an unsafe representation change with a much larger blast radius than
this phase's single responsibility. It is recorded here so the 8-byte goal is
tracked rather than silently claimed as done.
