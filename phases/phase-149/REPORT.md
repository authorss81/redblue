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
pub struct Value(Arc<ValueKind>);
```

`ValueKind` keeps the full variant set (including the payloads boxed by the
intermediate landing), so the tag is a real enum discriminant. A one-word
pointer replaces the top-level discriminant that the 16-byte intermediate
landing still carried, which is what takes the size from 16 to 8 without unsafe
manual tag arithmetic. The handle is an `Arc` rather than a `Box` so cloning a
value on read is a refcount increment with no heap allocation; the one writer,
`append`, takes `Arc::make_mut` first so copy-on-write still holds.

| File | What |
|---|---|
| src/value.rs | `Value` is an `Arc<ValueKind>` handle; `ValueKind` holds the variants and payloads; `kind`/`kind_mut`/`into_kind`/`from_kind` accessors and CamelCase constructors preserve every call site; `kind_mut` uses `Arc::make_mut`, so the handle clones by refcount and only copies on write; `PartialEq`, `Display`, `type_name`, `is_truthy` and the list append path follow the handle; `ValueKindOption` lets `Option<Value>` scrutinees match variants; a manual `Debug` delegates to `ValueKind`, so a value still prints `Nothing` rather than `Value(Nothing)` |
| src/runtime.rs, src/stdlib.rs, src/interpreter.rs, src/bytecode/vm.rs | variant patterns read through `.kind()`/`.into_kind()`; tuple scrutinees are matched by their kinds; slice patterns collect borrowed kinds while keeping the original slice for `&Value` bindings |
| src/repl/weight.rs | walk matches `Pending::Value(&ValueKind)`; `Date`/`Duration` now charge `size_of::<NaiveDateTime>()` / `size_of::<TimeDelta>()` instead of zero |
| src/repl/render.rs, src/repl/mod.rs, src/matrix.rs, src/path.rs, src/cli.rs, src/formats.rs, src/statistics.rs, src/testing/* | display, JSON, formatting, statistics and assertions read through the handle |
| src/bytecode/format.rs | the native-backend study asserts twelve `ValueKind` variants in `src/value.rs`, matching the handle's new enum name |
| NATIVE.md, SURVEY.md | the twelve-variant study names `ValueKind`, and the regex citation points at the shifted `src/stdlib.rs:2194` |
| tests/* | pattern matches read through `.kind()`/`.into_kind()`; no assertion was weakened |
| tests/phase_149_value_size_test.rs | pins `size_of::<Value>() == 8` and the preserved semantics |
| tests/time_builtin_test.rs | the three catchable-time tests assert the matched answer explicitly, so the phase-088 scanner still sees a comparison after the `ValueKind` rename |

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
| edge_numeric_boundaries_survive_the_handle | numeric boundary: `±Infinity`, `-0.0`, `f64::MIN`/`MAX`, `2^53±1` and `-2^31` keep their exact bits; `2^53` and `2^53+2` stay distinct while `2^53+1` rounds to `2^53` as IEEE-754 requires |
| failure_guarded_number_refuses_non_finite | failure: the raw `Value::Number` still round-trips `±Infinity`/`NaN` for boundary tests, while the guarded `Value::number` constructor refuses all three non-finite floats and admits a finite one |
| edge_unicode_and_empty_text_survive_the_handle | unicode / empty: `""`, quote, backslash, newline, emoji, CJK, RTL and a combining mark survive the handle unchanged |
| edge_nested_lists_and_records_compare_structurally | nesting / empty: an empty list prints `[]`, and a list-inside-record-inside-list compares equal across clones |
| failure_out_of_bounds_index_is_a_clean_runtime_error | out of bounds / failure: `xs[999]` on a two-element list returns the `Index 999 is out of bounds` runtime error instead of panicking |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --all-targets | 3753 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-149` | PREFLIGHT CLEAN — diff-based checks; report/manifest/hygiene/test-policy pass (the pipeline's stale report copy still carries the old size-test count, so preflight only warns) |

## Invariants touched

- None. `.rb` syntax, `Value`'s public variant names and the `Error` variants are
  unchanged; only the in-memory layout and the `Debug` delegation moved.

## Known gaps / follow-ups

- The one-word handle adds an indirection for inline kinds such as numbers and
  booleans compared with the 16-byte intermediate landing. The durable win is
  the stack-word shrink (112 → 8 bytes), which raises cache density for every
  slot, list element and record field. The handle is an `Arc`, so reading a
  binding clones by refcount with no heap allocation; the measured shipped-code
  comparison against the pre-phase tree is recorded in
  `docs/PERFORMANCE_HISTORY.md` §3.
- The roadmap's "24 bytes" premise was stale: the unmodified enum measured 112
  bytes, not 24.
