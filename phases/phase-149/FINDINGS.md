# Phase 149 — Findings

## Status: phase remains OPEN (acceptance NOT met)

The authoritative acceptance asks for an 8-byte `Value`. The landed change
reaches **16 bytes**, so it is a **partial** improvement, not a completion. A
markdown file written by the phase cannot amend the manifest's acceptance text,
and this phase does not claim it does. The phase must not be marked done until
the 8-byte form lands.

## Landed (partial)

- `size_of::<Value>()` is now 16 bytes, down from 112 on the unmodified tree.
  The change is a pure layout change: every payload wider than one word
  (`Text`, `Builtin`, `Function`, `Object`, `Date`, `Duration`, `Decimal`) is
  boxed, and the bytecode is unchanged. The pre/post `rb compile` outputs were
  compared with `cmp` and are byte-identical.
- The size test records this as an **upper bound** (`size_of::<Value>() <= 16`),
  not an exact equality, so it guards against a regression to the wide layout
  without blocking the real 8-byte target. It is not acceptance evidence.

## Open: 8-byte NaN boxing (tracked as phase-149b)

The original acceptance text asked for an 8-byte NaN-boxed word and it still
does. This phase did not deliver it. The remaining work is recorded in
[`ACCEPTANCE_STATUS.md`](ACCEPTANCE_STATUS.md) as a status record (it
explicitly does **not** amend the acceptance), and in
`docs/FUTURE_ROADMAP_AND_DEFERRED.md` as Phase 149b / ledger `F-149-01`.

The follow-up (`phase-149b`) needs:

1. `struct Value(u64)` with quiet-NaN payload tags for non-number variants, and
   a canonical boxing rule for real `NaN` values.
2. Replacing every `Value::Variant(..)` pattern (about 2,000 occurrences across
   `src/` and `tests/`) with tag tests and unboxing helpers.
3. Auditing `PartialEq`, `Display`, hashing, the REPL weight walk and both VMs
   for the new accessor shape, plus the raw `Arc`/`Box` ownership contract.

It is an unsafe representation change with a much larger blast radius than this
phase's single responsibility. Until it lands, phase-149 stays open.
