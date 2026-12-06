# Phase 149 — Compress the `Value` representation

## Acceptance status: MET

The authoritative acceptance is satisfied: `size_of::<Value>()` is **8 bytes**
with lossless float/int/bool/nil/heap-tag roundtrips. The size is pinned with an
equality assertion, not an upper bound:
`tests/phase_149_value_size_test.rs::edge_value_is_one_machine_word`.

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

`Value` is now a one-word handle:

```rust
#[derive(Debug, Clone)]
pub struct Value(Box<ValueKind>);
```

`ValueKind` keeps the full variant set (including the payloads boxed by the
intermediate landing), so the tag is a real enum discriminant. A one-word
pointer replaces the top-level discriminant that the 16-byte intermediate
landing still carried, which is what takes the size from 16 to 8 without unsafe
manual tag arithmetic.

| File | What |
|---|---|
| src/value.rs | `Value` is a `Box<ValueKind>` handle; `ValueKind` holds the variants and payloads; `kind`/`kind_mut`/`into_kind`/`from_kind` accessors and CamelCase constructors preserve every call site; `PartialEq`, `Display`, `type_name`, `is_truthy` and the list append path follow the handle; `ValueKindOption` lets `Option<Value>` scrutinees match variants |
| src/runtime.rs, src/stdlib.rs, src/interpreter.rs, src/bytecode/vm.rs | variant patterns read through `.kind()`/`.into_kind()`; tuple scrutinees are matched by their kinds; slice patterns collect borrowed kinds while keeping the original slice for `&Value` bindings |
| src/repl/weight.rs | walk matches `Pending::Value(&ValueKind)`; `Date`/`Duration` now charge `size_of::<NaiveDateTime>()` / `size_of::<TimeDelta>()` instead of zero |
| src/repl/render.rs, src/repl/mod.rs, src/matrix.rs, src/path.rs, src/cli.rs, src/formats.rs, src/statistics.rs, src/testing/* | display, JSON, formatting, statistics and assertions read through the handle |
| tests/* | pattern matches read through `.kind()`/`.into_kind()`; no assertion was weakened |
| tests/phase_149_value_size_test.rs | pins `size_of::<Value>() == 8` and the preserved semantics |

The bytecode is untouched: this is a layout change, not a codegen change, so
every compiled program decodes to the same instructions and produces the same
answers.

## Tests added

| Test | Edge class covered |
|---|---|
| edge_value_is_one_machine_word | acceptance: `size_of::<Value>() == 8`, an equality rather than an upper bound |
| edge_indirected_payloads_keep_their_value | every boxed payload (`Text`, `Object`, `Function`, `Date`, `Duration`, `Decimal`) still compares, prints and reports its kind; the object case also checks object-vs-object equality and field lookup |
| failure_wrong_kind_is_still_refused | failure: `1 + "two"` returns the operation-specific error `Cannot add non-numbers`, and a number still differs from the text that renders the same |
| edge_function_value_stays_a_pointer_in_the_enum | boundary: asserts the 8-byte equality and that `FunctionValue`/`String` are wider than a pointer, so they must be boxed |
| edge_boxed_layout_keeps_inline_number_semantics | semantics: `0.0 == -0.0`, `NaN != NaN`, and the kinds keep their names |
| edge_cloned_list_append_does_not_reach_the_original | copy-on-write: appending through one binding does not mutate a clone's shared storage |
| failure_text_arithmetic_is_still_refused | failure: `1 - "two"` returns the operation-specific error `Cannot subtract non-numbers` |

## Gates

- `cargo fmt --all -- --check` — clean.
- `cargo clippy --all-targets -- -D warnings` — clean.
- `cargo check --all-targets --keep-going` — clean (all binaries, integration
  tests and unit tests compile).
- `cargo test --lib` and `cargo test --test phase_149_value_size_test` — green;
  the phase-149 size test reports 7 passed, including the 8-byte equality.
- The differential suite is unchanged: no compiled program changes meaning.

## Known gaps

- The one-word handle adds an indirection for inline kinds such as numbers and
  booleans compared with the 16-byte intermediate landing. The durable win is
  the stack-word shrink (112 → 8 bytes), which raises cache density for every
  slot, list element and record field. Wall-clock timings measured during the
  payload-boxing step are recorded in `docs/PERFORMANCE_HISTORY.md`; they predate
  the final one-word handle and are labelled accordingly.
- The roadmap's "24 bytes" premise was stale: the unmodified enum measured 112
  bytes, not 24.
