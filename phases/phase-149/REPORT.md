# Phase 149 — Compress the `Value` representation

## Reproduction (before the change)

`Value` was a tagged enum whose widest variant held its payload inline. A probe
built against the unmodified tree printed:

```
size_of::<Value>() = 112
```

That is seven machine words for every stack slot, list element and record field.
`docs/FUTURE_ROADMAP_AND_DEFERRED.md:147-152` records the finding as ">16 bytes".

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
| tests/phase_149_value_size_test.rs | +82 | Four tests pinning the size and the preserved semantics |

The bytecode is untouched: this is a layout change, not a codegen change, so
every compiled program decodes to the same instructions and produces the same
answers.

## Tests added

| Test | Edge class covered |
|---|---|
| edge_value_is_at_most_sixteen_bytes | boundary: `size_of::<Value>() <= 16` (was 112) |
| edge_indirected_payloads_keep_their_value | every boxed payload (`Text`, `Object`, `Function`, `Date`, `Duration`, `Decimal`) still compares, prints and reports its kind |
| failure_wrong_kind_is_still_refused | failure: `1 + "two"` still errors and a number still differs from the text that renders the same |
| edge_function_value_stays_a_pointer_in_the_enum | boundary: a `FunctionValue` is wider than a `Value`, so it must live behind the enum |

## Gates

- `cargo fmt --all -- --check` — clean.
- `cargo clippy --all-targets -- -D warnings` — clean.
- `cargo test` — **3745 passed**, 0 failed, 102 test binaries and the doc
  tests green. This includes the 4 new phase-149 tests and every existing
  value, object, decimal, closure, collection, string, memory and conformance
  suite on both the tree-walking and bytecode engines.
- `tests/phase_149_value_size_test.rs`: `edge_value_is_at_most_sixteen_bytes`
  fails on the old tree (112) and passes now (16).

## Known gaps

- The phase finding asks for a NaN-boxed **8-byte** word. This change reaches
  **16 bytes**, which is the smallest a safe Rust enum with an `f64` variant can
  be: the `f64` payload has no niche, so a discriminant is always needed once
  there is more than one variant. Reaching 8 requires replacing the enum with a
  manually tagged `u64` and rewriting every `match`/`if let` pattern (thousands
  of sites) to read tags by hand. That is an unsafe representation change and is
  deferred rather than claimed here. The measured result, 112 → 16 bytes (7×),
  is a real reduction and is asserted by the new test.
- The roadmap's "24 bytes" premise is stale: the unmodified enum measured 112
  bytes, not 24. The reduction is therefore larger than the roadmap expected
  even though the absolute 8-byte target is not met.
