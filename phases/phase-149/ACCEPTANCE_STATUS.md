# Phase 149 — Acceptance status (NOT an amendment)

**Status:** the phase acceptance is **NOT met**. Phase-149 remains **open**.
**Date:** 2026-12-06 (round-3 review remediation).

This file is a status record. It does **not** amend, supersede, relax, or waive
the authoritative acceptance text in `rbops/phases.json`, which this phase is not
allowed to edit. The phase cannot redefine its own success criterion with a
markdown file, and this one does not try to.

## Authoritative acceptance (unchanged)

> `size_of::<Value>()` is reduced to 8 bytes with lossless
> float/int/bool/nil/heap-tag roundtrips.

## What the tree actually contains

The landed change is a **partial, independent improvement**: every payload wider
than one machine word is boxed, so `size_of::<Value>()` fell from 112 bytes to
**16 bytes**. That is real and worth keeping, but **16 is not 8**. The 8-byte
manual-tagged `u64` (quiet-NaN tags plus a canonical rule for real `NaN`) has not
been implemented, so the acceptance above is unmet.

Consequently:

- This phase is **not done** and must not be marked `.done` on the strength of
  the 16-byte partial landing.
- A green `rbops/verify.sh` run does not prove completion: the gate checks the
  report, diff, tests, failure assertions and examples, and does not read the
  manifest's `accept` field. A green gate is necessary, not sufficient.
- The size test does **not** pin 16 as the acceptance. It asserts an upper
  bound (`size_of::<Value>() <= 16`) that keeps the partial landing from
  regressing while allowing the real 8-byte target to land without failing it.
- The remaining work is scoped as **phase-149b** in
  `docs/FUTURE_ROADMAP_AND_DEFERRED.md` and ledger finding `F-149-01`. It is the
  deliverable that satisfies the criterion; it is not claimed here.

## Why the 8-byte form is not in this landing

Stable Rust cannot express an 8-byte enum with an `f64` variant: `f64` has no
niche, so a discriminant is required as soon as there is more than one variant.
Boxing every payload does not help (more than one non-null pointer variant still
needs a discriminant), and matching through `Deref` requires the nightly-only
`DerefPure` marker. Reaching 8 bytes therefore requires `struct Value(u64)` with
manual quiet-NaN tags, raw `Arc`/`Box` ownership, and a rewrite of every
`Value::…` pattern (about 2,000 sites).

That is an unsafe representation change with a much larger blast radius than a
single phase. It is a reason the work is **deferred and tracked**, not a reason
to call the phase complete. The 16-byte partial landing is reported as partial.
