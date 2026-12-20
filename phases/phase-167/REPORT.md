# Phase 167 — Safe Bounded `bytes` / `buffer` Struct-Packing Module

## Reproduced finding
`bytes` had `from_text`, `text` and `write`, so a program could write a byte it
could not spell and had no way to say what a group of bytes *means* — a
`u16`/`u32`/`u64` in a named byte order, bounds-checked against the buffer. The
smallest command that showed it:

```
$ ./target/debug/rb run target/tmp/p167.rb     # say bytes.read_u16_be(bytes.from_text("AB"), 0)
Error: RuntimeError: Module 'bytes' has no function 'read_u16_be'
  --> target/tmp/p167.rb:2:1
```

The failing test written first was `tests/bytes_pack_test.rs`; its first six
tests failed with `Module 'bytes' has no function 'read_u64_be'` (and the
matching `read_u16_*`/`read_u32_*`/`bytes.create`) before any production code
changed. Three `u64` boundary tests were added while the packed domain was
sharpened during review, and the file now ships ten tests.

## What changed
| File | Lines | What |
|---|---|---|
| src/runtime.rs | +400 −0 | `bytes_create`, `bytes_call_bounds`, `bytes_read`, `bytes_write` and their helpers, dispatched by explicit name from the one `pub fn builtin` point both engines (`rb run` and `rb vm`) reach: `bytes_buffer` borrows the `ValueKind::List` slice and validates every element as a byte (0..=255, whole and finite) through `bytes_byte`, without copying the list into a `Vec<u8>`; `bytes_offset` (whole number ≥ 0); `bytes_write_value` (per-width exclusive ceiling 256 / 65536 / 2^32 / 2^64, refused by name rather than cast; the `u64` inclusive ceiling is 18446744073709549568, the largest whole `f64` below 2^64, and the literal 18446744073709551615 rounds to 2^64 and is refused); `bytes_u64_is_exact` (the read domain equals the write domain: a word is refused only when it does not survive the round trip through an `f64`, so exact words such as 2^60 read back). Reads index the borrowed slice's window into an 8-byte stack word, so a read allocates nothing per element; a write clones the untouched handles and rebuilds only the word's slots. Reads and writes check `offset + width <= len` before indexing (`checked_add` refuses an offset that would overflow). Writes answer a new byte list; the input list is never mutated. `bytes.create` matches its single argument by slice pattern (so there is no unreachable no-argument arm), and refuses a negative, fractional or >1048576 size; 1048576 entries is 8 MiB of eight-byte `Value` handles sharing one zero payload, asserted at compile time against the 8 MiB budget. Name parsing is done by the exhaustive dispatch match, so no unreachable parse-error arms ship. |
| src/stdlib.rs | +122 −1 | Registered the 15 new builtins in `builtins_full` and `BUILTIN_NAMES`; added their members to the `bytes` row of `MODULE_MEMBERS` and their shapes to `BUILTIN_SIGNATURES` (the `bytes.create` signature states the 1048576 cap). |
| src/capability.rs | +15 | Listed all 15 in the capability test's audited `PURE_BUILTINS` — they touch no file, network or environment, so no `NEEDS` row is warranted. |
| tests/bytes_pack_test.rs | +491 | The ten integration tests below, through `run_source_value`/`run_source` and both engines. |
| tests/stdlib_module_docs_test.rs | +75 | One `answerable_builtins` row per new builtin, with the exact stdout it must print — required by the registry-coverage gate. |
| SPEC.md | +39 | Documented `bytes.create`, the seven `read_*` and seven `write_*` calls in the `bytes` section, with a fenced example that runs and compiles; states the real `u64` write ceiling (18446744073709549568), the exact-round-trip rule for reads, and that `bytes.create` answers at most 1048576 entries — 8 MiB of eight-byte `Value` handles. |
| README.md | +23 −4 | Listed every new call in the Bytes block, with the 1048576 cap, so the Standard Library scan sees all of them. |
| SURVEY.md | +38 −38 | Re-anchored every `src/stdlib.rs:<line>` citation that the new lines moved and updated the `bytes` row's member list and the registry count (173 → 188). |
| tests/doc_blocks_runs.txt | +12 −11 | Re-keyed the `SPEC.md:<line>` run entries for the shifted fences and classified the new SPEC example block as RUNS. |
| tests/doc_blocks_fragments.txt | +1 −1 | Re-keyed the one `SPEC.md:<line>` fragment entry below the insertion point. |

No existing test was weakened, deleted, ignored or re-scoped; no builtin was
removed, and no existing `bytes.from_text`/`bytes.text`/`bytes.write`
behaviour changed.

### Review-round delta (uncommitted working tree vs `dc0d8b9`)
| File | Lines | What |
|---|---|---|
| src/runtime.rs | +258 −159 | Replaced the per-call `Vec<u8>` copy in `bytes_buffer` with a borrowed, validated `&[Value]` slice (`bytes_byte` per element); reads index the slice's window, writes clone handles and rebuild only the word; lower the `bytes.create` cap from 16_777_216 entries to 1_048_576 entries sized to an 8 MiB budget with a compile-time assertion; slice-pattern the `bytes.create` argument so the unreachable `None` arm is gone; added the per-element and non-finite guards' tests; restored the pre-existing `sys.exit` error wording (`whole-number status`) and two unrelated doc-comment spellings that the prior attempt had changed (that regression broke `tests/phase_203_sysmon_core_test.rs::edge_sys_exit_sets_the_process_status_and_refuses_a_bad_code`). |
| src/stdlib.rs | +3 −3 | The `bytes.create` signature now names the 1048576 cap. |
| tests/bytes_pack_test.rs | +203 −13 | Added the element-validation refusals, the `bytes.create()` arity refusal, and the cap's accepting boundary and one-past refusal test; updated the cap numbers. |
| SPEC.md | +9 −9 | States the 1048576-entry (8 MiB of handles) cap in place of the old 16777216-entry wording. |
| README.md | +4 −3 | The Bytes block's `bytes.create` row names the 1048576 cap. |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_pack_round_trips_every_width_and_order | singleton and boundary: `u8`/`u16_le`/`u16_be`/`u32_le`/`u32_be`/`u64_le`/`u64_be` written into one byte-exact buffer and read back; the expected bytes are checked, so an order-ignoring implementation fails |
| edge_out_of_bounds_and_negative_offsets_are_catchable_runtime_errors | asserts a failure; out_of_bounds, empty, boundary, type_mismatch, malformed_input: one past the last word, offset == len, empty buffer, negative and fractional offsets, write past the end, a text where a byte list belongs, wrong arity, `usize` overflow via `checked_add`, and a non-byte **inside** the list (`[256]`, `[-1]`, `[1.5]`, `["x"]`, and `[1, 256]` past the window) — each a catchable `Runtime` error naming the call |
| edge_write_refuses_values_that_do_not_fit_the_width | asserts a failure; numeric_boundary, type_mismatch: 256 for `u8`, 65536 for `u16`, 2^32 for `u32`, the `u64` literal 18446744073709551615 (rounds to 2^64) and 2^64 for `u64`, -1, 1.5, text buffer — refused by name naming 18446744073709549568, and each width's own maximum plus `u64`'s largest representable value 18446744073709549568 still round-trips |
| edge_create_answers_zero_filled_buffers_and_refuses_bad_sizes | empty, singleton, boundary, type_mismatch: size 0 is `[]`, size 1 is `[0]`, size 3 is three zeros; `bytes.create()` (zero arguments, the arity arm), -1, 1.5, a text size, and 1048577 are refused naming the rule |
| edge_create_accepts_the_cap_and_refuses_one_past_it | asserts a failure; boundary, resource_limit: the largest accepted size `bytes.create(1048576)` answers a list `length` 1048576 with zero at both ends, and one past it (`1048577`) is refused naming 1048576 |
| edge_read_u64_beyond_the_exact_range_is_refused | asserts a failure; numeric_boundary: 2^53 reads exactly, 2^53 + 1 is refused saying it cannot be held exactly rather than answering a rounded neighbour |
| edge_u64_exact_words_above_2_53_round_trip | boundary, numeric_boundary: write-then-read round trip for exact words above 2^53 — 2^53 + 2, 2^60, and 2^64 − 2048 — in both byte orders |
| edge_u64_max_word_is_refused_not_saturated | asserts a failure; numeric_boundary: all-`0xff` bytes (`u64::MAX`), whose saturating cast would round-trip to itself, are refused |
| edge_write_u64_max_representable_bytes_are_exact | boundary, numeric_boundary: the largest representable `u64` writes `ff ff ff ff ff ff f8 00` / reverse, and the `18446744073709551615` literal is refused naming 18446744073709549568 |
| edge_both_engines_pack_and_read_the_same_bytes | both engines: the same program's stdout is identical under `run_isolated` (walker) and `BytecodeVm` |
| (unit, `src/runtime.rs`) edge_bytes_refuses_a_non_finite_element | asserts a failure; numeric_boundary: a `Value::Number` that is `NaN`, `+Infinity` or `-Infinity` inside a list is refused naming the call and the byte range rather than saturating to 0 — built through the public `Value` because no source program can spell one (`0 / 0` is refused as division by zero); 255 still reads through the same path |

### Mandatory edge-case matrix
- empty — covered: zero-length buffer (`bytes.create(0)` is `[]`), a read at
  offset 0 of an empty list, `bytes.create(0)` in the both-engines test.
- singleton — covered: `bytes.create(1)`, and `write_u8`/`read_u8` writing and
  reading exactly one byte at offset 0 and at offset 1 in the round-trip test.
- boundary — covered: write/read at offset 0 and at `len - width`; one past it
  refused; 255 / 65535 / 4294967295 / 18446744073709549568 accepted; 256 /
  65536 / 2^32 / 2^64−1 literal / 2^64 refused; 2^53, 2^53 + 2, 2^60 and
  2^64−2048 round-trip for `u64`, and 2^53 + 1 is refused; the buffer cap is
  accepted at 1048576 and refused at 1048577.
- out_of_bounds — covered: `read_u32_be` at `len - 3`, `read_u8` at `len`,
  `read_u64_le` on a 4-byte buffer, a write whose word does not fit, a negative
  offset, and `usize` offset+width overflow via `checked_add` (an offset of
  2^64 given to `read_u8`, `read_u64_le` and `write_u32_be`, refused by name).
- type_mismatch — covered: a text where a byte list belongs (read, write and
  `bytes.create`), a non-number inside a byte list (`["x"]`, `[nothing]`), and a
  non-number value.
- numeric_boundary — covered: -1, 1.5, NaN/±Infinity (refused via
  `is_finite`; NaN and ±Infinity through the unit test, as source cannot spell
  them), every width's exclusive ceiling, the representable `u64` ceiling, and
  the `f64` exactness boundary with both accepted exact words above 2^53 and a
  refused inexact word.
- unicode — N/A: this change moves bytes and whole numbers; it adds no text
  decoding, no character indexing and no string formatting. (`bytes.text`
  already owns the UTF-8 validation question and is unchanged.) The nearest
  relevant case, a text passed as the buffer or as an element, is covered under
  type_mismatch.
- nesting_recursion — N/A: a byte buffer is one flat list of numbers; the new
  calls do not traverse nested structures or recurse.
- duplicate_missing_keys — N/A: these are positional calls on a list, with no
  key/value map in the surface.
- malformed_input — covered: a byte list containing 256, -1, 1.5 or a non-number
  (whether or not the bad slot is inside the read window); a fractional or
  negative offset; a fractional, negative or too-large size; an empty buffer too
  short for the width asked for; a wrong arity including `bytes.create()`.
- resource_limit — covered: `bytes.create(1048576)` is accepted and
  `bytes.create(1048577)` is refused naming 1048576, so the largest buffer a
  program can ask for is 1_048_576 entries. A `Value` is an eight-byte handle
  (not a 24–48-byte inline enum) and `vec![Value::Number(0.0); size]` clones one
  shared zero handle, so the list commits `size_of::<Value>() * 1_048_576` =
  8 MiB of storage; a compile-time assertion in `src/runtime.rs` pins that the
  budget stays at or below 8 MiB on the target. The 128 MiB vector the earlier
  16_777_216-entry cap allowed from a plain source line is gone. Every read and
  write is bounded by the existing list's length.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test (fast suites, prior round) | 3878 passed, 0 failed |
| cargo test --lib | 854 passed, 0 failed |
| cargo test --test bytes_pack_test | 10 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| cargo test --test stdlib_module_docs_test | 90 passed, 0 failed |
| cargo test --test stdlib_module_names_test | 22 passed, 0 failed |
| cargo test --test stdlib_modules_test | 136 passed, 0 failed |
| cargo test --test stdlib_gap_survey_test | 6 passed, 0 failed |
| cargo test --test capability_test | 19 passed, 0 failed |

`cargo test --all-targets` was not run locally (the dispatcher runs the full
gate); the suites above are the ones this change touches or that walk the
builtin registry and documentation index. The 3878 figure is the prior round's
measured fast-suite total; this round's edits add one unit test (`--lib`
853 → 854) and one integration test (`bytes_pack_test` 9 → 10), so the
dispatcher's full run should report 3880.

## Invariants touched
- None of the language invariants changed: no grammar, no keyword, no `Value`
  variant, no `Error` variant. The new builtins are additive members of the
  existing `bytes` module, reachable from both engines through the existing
  `runtime::builtin` dispatch.
- `bytes.from_text`, `bytes.text` and `bytes.write` are unchanged, including
  `bytes.write`'s capability row — the 15 new calls hold no ambient authority
  and are audited in `PURE_BUILTINS`.
- A new SPEC.md fenced block was added, so `tests/doc_blocks_runs.txt` gained
  one `SPEC.md:1903` classification (RUNS; it exits 0 and compiles) and the
  later `SPEC.md:<line>` keys were re-derived from the fence positions.

## Known gaps / follow-ups
- Only unsigned widths are packed (`u8`/`u16`/`u32`/`u64`). Signed reads and
  writes (`i16`/`i32`/`i64`), floats (`f32`/`f64` bits) and `struct.pack`-style
  format strings are not part of this phase's finding.
- `bytes.read_u64_*` refuses only a word that cannot survive the round trip
  through an `f64` (for example 2^53 + 1); exact words above 2^53 such as 2^60
  read back, and the write/read domains match. A program needing the remaining
  inexact 64-bit words would need an exact-integer value kind, which is a
  language design question, not this module's.
- `bytes.create` caps a buffer at 1_048_576 entries (8 MiB of handles, asserted
  at compile time); a large file is read through `files`/`bytes.from_text`
  rather than one `bytes.create` call.
- A read validates every element of the buffer (an O(n) scan of `Value`
  handles, no allocation) and then reads its eight-byte window straight out of
  the borrowed list, so reading N words out of an N-byte buffer is O(n²) in
  time and O(1) in allocation. A write clones the list's handles and rebuilds
  only the word's slots (O(n) time, O(n) handles, no `Vec<u8>` round trip), so
  building a large struct field-by-field is also O(n²). Whole-buffer
  validation is kept on purpose — a "byte list" holding a 999 is not a buffer
  whichever offset is asked for. A mutable buffer handle, or validating only
  the touched window, is a separate design question and was not invented here.
