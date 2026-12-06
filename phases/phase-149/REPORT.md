# Phase 149 — Compress the `Value` representation

## Acceptance status: NOT MET — phase remains open

The authoritative acceptance is unchanged: `size_of::<Value>()` must be reduced
to **8 bytes** with lossless float/int/bool/nil/heap-tag roundtrips. This phase
does **not** meet it, and no file written by the phase can amend it. The phase
therefore remains **open** and must not be marked done on the strength of the
16-byte partial landing.

What the tree contains is a partial, independent improvement:

- `size_of::<Value>()` is 16 (down from 112), with every payload wider than one
  word behind a pointer. That is real and worth keeping, but 16 is not 8.
- The full differential suite is unchanged; no compiled program changes meaning.
- The change is measured and recorded in `docs/PERFORMANCE_HISTORY.md`, including
  wall-clock timings and actual heap allocations — not just the enum size.

The remaining 8-byte manual-tagged `u64` work is scoped as `phase-149b`
(`docs/FUTURE_ROADMAP_AND_DEFERRED.md`, ledger `F-149-01`). It is the deliverable
that satisfies the acceptance; it is not claimed here. See
[`ACCEPTANCE_STATUS.md`](ACCEPTANCE_STATUS.md) for the status record
(which explicitly does not amend anything).

## Reproduction (before the change)

`Value` was a tagged enum whose widest variant held its payload inline. A probe
built against the unmodified tree printed:

```
size_of::<Value>() = 112
```

That is seven machine words for every stack slot, list element and record field.
`docs/FUTURE_ROADMAP_AND_DEFERRED.md` records the original finding as `>16 bytes`
(and its stale "24 bytes" premise).

## What changed

Every variant that carried more than one machine word now carries a pointer
instead of the payload. `FunctionValue` (104 bytes), `Decimal` (exact `i128`),
`Text`/`Builtin` (`String`, 24 bytes), `Object` (a `String` plus shared fields),
`Date` (`NaiveDateTime`) and `Duration` (`TimeDelta`) all move behind a `Box`,
so the enum's widest inline payload is one word.

| File | Lines | What |
|---|---|---|
| src/value.rs | +76 −38 | `Text`, `Builtin`, `Function`, `Date`, `Duration` and `Decimal` now hold `Box<…>`; `Object` holds `Box<ObjectValue>` (new `name`/`fields` struct); constructors, `PartialEq`, `Display`, `type_name`, `is_truthy` and the cache-walk updated; `Value` enum is now 16 bytes |
| src/runtime.rs | +96 −86 | Decimal arithmetic unboxes its operands; date/duration arithmetic unboxes and re-boxes its results; object matching reads `object.name`/`object.fields`; JSON and property access unbox the date |
| src/stdlib.rs | +40 −40 | Builtin and decimal constructors, text returns and object helpers box their payloads |
| src/interpreter.rs, src/bytecode/vm.rs | +22 −18 | Function construction boxes `FunctionValue`; object type names read through the box; the lru-cache method declaration reads the boxed name |
| src/repl/render.rs, src/repl/weight.rs, src/repl/mod.rs | +30 −28 | Object rendering/introspection and the deep-size walk read the boxed object; function constructor helpers box |
| src/matrix.rs, src/path.rs, src/testing/runner.rs | +10 −10 | Object conversions and type identity follow the boxed object |
| src/lib.rs | +1 −1 | Re-exports `Fields` so a test can construct an object |
| tests/* | +90 −60 | Existing tests construct the now-boxed variants; no assertion was weakened |
| src/bytecode/format.rs, NATIVE.md | +7 −7 | Source-line citations updated for the shifted lines |
| SURVEY.md | +1 −1 | `regex_builtin` citation updated for the shifted line |
| tests/phase_149_value_size_test.rs | +145 | Seven tests pinning the partial layout (an upper bound of 16 bytes, forward-compatible with the 8-byte target), payload widths, copy-on-write and the preserved semantics |

The bytecode is untouched: this is a layout change, not a codegen change, so
every compiled program decodes to the same instructions and produces the same
answers. This was checked, not assumed: `examples/fizzbuzz.rb` compiled with the
pre-change binary and with this tree is byte-identical (see Gates).

## Tests added

| Test | Edge class covered |
|---|---|
| edge_partial_landing_stays_at_or_below_sixteen_bytes | boundary guard: `size_of::<Value>() <= 16` so the partial landing (was 112) cannot regress, while the still-open 8-byte target is free to land without breaking this test |
| edge_indirected_payloads_keep_their_value | every boxed payload (`Text`, `Object`, `Function`, `Date`, `Duration`, `Decimal`) still compares, prints and reports its kind; the object case also checks object-vs-object equality and field lookup |
| failure_wrong_kind_is_still_refused | failure: `1 + "two"` returns the operation-specific error `Cannot add non-numbers`, and a number still differs from the text that renders the same |
| edge_function_value_stays_a_pointer_in_the_enum | boundary: asserts `Value` stays at or below the 16-byte partial landing and that each payload (`FunctionValue`, `String`) is wider than a pointer, so it must be boxed |
| edge_boxed_layout_keeps_inline_number_semantics | semantics: `0.0 == -0.0`, `NaN != NaN`, and the inline kinds keep their names |
| edge_cloned_list_append_does_not_reach_the_original | copy-on-write: appending through one binding does not mutate a clone's shared storage |
| failure_text_arithmetic_is_still_refused | failure: `1 - "two"` returns the operation-specific error `Cannot subtract non-numbers` |

## Gates

- `cargo fmt --all -- --check` — clean.
- `cargo clippy --all-targets -- -D warnings` — clean.
- `cargo test` — **3748 passed**, 0 failed, 102 test binaries and the doc
  tests green. This includes the 7 phase-149 tests and every existing
  value, object, decimal, closure, collection, string, memory and conformance
  suite on both the tree-walking and bytecode engines.
- `tests/phase_149_value_size_test.rs`: `edge_partial_landing_stays_at_or_below_sixteen_bytes`
  fails on the old tree (112) and passes now (16). This is **partial-landing
  evidence only**: it records the regression bound, not the phase acceptance.
  The acceptance is still 8 bytes and is still unmet; the bound is written so a
  future 8-byte landing keeps this test green instead of tripping it.
- Bytecode fixed point: the pre-change binary and this tree were both run as
  `rb compile examples/fizzbuzz.rb -o <out>.rbc`; `cmp` reports the two `.rbc`
  files identical (1076 bytes each).
- Wall-clock (same machine, alternating pre/post runs, median of five):
  `primes(1000)` 14.606 ms → 12.628 ms; `fibonacci(20)` 0.485 ms → 0.437 ms;
  `concat(200)` 0.541 ms → 0.507 ms; `lex(200)` 0.269 ms → 0.278 ms. The full
  table, allocations and hardware are in `docs/PERFORMANCE_HISTORY.md` §3.

## Known gaps

- **The phase acceptance is not met.** The authoritative target is 8 bytes; the
  partial landing reaches 16. The phase stays open and the remaining work is
  tracked as `phase-149b` / `F-149-01`, not claimed as done.
- The wall-clock gain is modest and workload-dependent. The $1.15\times$ figure
  is the **ratio of the summed medians**, not an aggregate median: the median of
  the four per-workload speedups is about $1.09\times$, and `lex(200)` actually
  **regressed** (0.269 ms → 0.278 ms, about 3%). The durable win is the
  stack-word shrink (112 → 16 bytes), which raises cache density for every slot,
  list element and record field.
- The roadmap's "24 bytes" premise was stale: the unmodified enum measured 112
  bytes, not 24, so the landed compression is larger than the roadmap expected
  even against the still-open 8-byte target.
