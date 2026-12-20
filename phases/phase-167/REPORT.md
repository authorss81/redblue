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

The failing test written first was `tests/bytes_pack_test.rs`; all six tests
failed with `Module 'bytes' has no function 'read_u64_be'` (and the matching
`read_u16_*`/`read_u32_*`/`bytes.create`) before any production code changed.

## What changed
| File | Lines | What |
|---|---|---|
| src/runtime.rs | +304 −3 | `bytes_pack_builtin` and its three helpers, called from the one `pub fn builtin` dispatch point both engines (`rb run` and `rb vm`) reach: `bytes_width_and_order` (parses `u8`/`u16`/`u32`/`u64` plus `_le`/`_be` from the builtin name), `bytes_buffer` (byte list 0..=255, refused by name otherwise), `bytes_offset` (whole number ≥ 0), `bytes_write_value` (per-width exclusive ceiling 256 / 65536 / 2^32 / 2^64, refused by name rather than cast). Reads and writes check `offset + width <= len` before indexing (`bytes[offset..end]` is only reached after the bound passes and `checked_add` refuses an offset that would overflow), and a `read_u64` above 2^53 is refused because that is the first whole number an `f64` cannot hold. Writes answer a new byte list; the input list is never mutated. `bytes.create` refuses a negative, fractional or >16 MiB size. |
| src/stdlib.rs | +122 −1 | Registered the 15 new builtins in `builtins_full` and `BUILTIN_NAMES`; added their members to the `bytes` row of `MODULE_MEMBERS` and their shapes to `BUILTIN_SIGNATURES`. |
| src/capability.rs | +15 | Listed all 15 in the capability test's audited `PURE_BUILTINS` — they touch no file, network or environment, so no `NEEDS` row is warranted. |
| tests/bytes_pack_test.rs | +301 | The six integration tests below, through `run_source_value`/`run_source` and both engines. |
| tests/stdlib_module_docs_test.rs | +75 | One `answerable_builtins` row per new builtin, with the exact stdout it must print — required by the registry-coverage gate. |
| SPEC.md | +39 | Documented `bytes.create`, the seven `read_*` and seven `write_*` calls in the `bytes` section, with a fenced example that runs and compiles. |
| README.md | +22 −4 | Listed every new call in the Bytes block so the Standard Library scan sees all of them. |
| SURVEY.md | +38 −38 | Re-anchored every `src/stdlib.rs:<line>` citation that the new lines moved and updated the `bytes` row's member list and the registry count (173 → 188). |
| tests/doc_blocks_runs.txt | +12 −11 | Re-keyed the `SPEC.md:<line>` run entries for the shifted fences and classified the new SPEC example block as RUNS. |
| tests/doc_blocks_fragments.txt | +1 −1 | Re-keyed the one `SPEC.md:<line>` fragment entry below the insertion point. |

No existing test was weakened, deleted, ignored or re-scoped; no builtin was
removed, and no existing `bytes` behaviour changed.

## Tests added
| Test | Edge class covered |
|---|---|
| edge_pack_round_trips_every_width_and_order | singleton and boundary: `u8`/`u16_le`/`u16_be`/`u32_le`/`u32_be`/`u64_le`/`u64_be` written into one byte-exact buffer and read back; the expected bytes are checked, so an order-ignoring implementation fails |
| edge_out_of_bounds_and_negative_offsets_are_catchable_runtime_errors | asserts a failure; out_of_bounds, empty, boundary: one past the last word, offset == len, empty buffer, negative and fractional offsets, write past the end, a text where a byte list belongs, wrong arity — each a catchable `Runtime` error naming the call |
| edge_write_refuses_values_that_do_not_fit_the_width | asserts a failure; numeric_boundary, type_mismatch: 256 for `u8`, 65536 for `u16`, 2^32 for `u32`, 2^64 for `u64`, -1, 1.5, text buffer — refused by name, and each width's own maximum still round-trips |
| edge_create_answers_zero_filled_buffers_and_refuses_bad_sizes | empty, boundary, resource_limit, type_mismatch: size 0 is `[]`, size 1 and 3 are zero-filled, -1 / 1.5 / 16777217 / text refused |
| edge_read_u64_beyond_the_exact_range_is_refused | asserts a failure; numeric_boundary: 2^53 reads exactly, 2^53 + 2 is refused naming 9007199254740992 rather than answering a rounded neighbour |
| edge_both_engines_pack_and_read_the_same_bytes | both engines: the same program's stdout is identical under `run_isolated` (walker) and `BytecodeVm` |

### Mandatory edge-case matrix
- empty — covered: zero-length buffer (`bytes.create(0)` is `[]`), a read at
  offset 0 of an empty list, `bytes.create(0)` in the both-engines test.
- singleton — covered: `bytes.create(1)`, and `write_u8`/`read_u8` writing and
  reading exactly one byte at offset 0 and at offset 1 in the round-trip test.
- boundary — covered: write/read at offset 0 and at `len - width`; one past it
  refused; 255 / 65535 / 4294967295 / 2^64−1 accepted; 256 / 65536 / 2^32 /
  2^64 refused; 2^53 accepted and 2^53 + 2 refused for `u64`.
- out_of_bounds — covered: `read_u32_be` at `len - 3`, `read_u8` at `len`,
  `read_u64_le` on a 4-byte buffer, a write whose word does not fit, a negative
  offset, and `usize` offset+width overflow via `checked_add`.
- type_mismatch — covered: a text where a byte list belongs (read, write and
  `bytes.create`), a non-number inside a byte list, and a non-number value.
- numeric_boundary — covered: -1, 1.5, NaN/±Infinity (refused via
  `is_finite`), every width's exclusive ceiling, and the 2^53 `f64` exactness
  boundary.
- unicode — N/A: this change moves bytes and whole numbers; it adds no text
  decoding, no character indexing and no string formatting. (`bytes.text`
  already owns the UTF-8 validation question and is unchanged.) The nearest
  relevant case, a text passed as the buffer, is covered under type_mismatch.
- nesting_recursion — N/A: a byte buffer is one flat list of numbers; the new
  calls do not traverse nested structures or recurse.
- duplicate_missing_keys — N/A: these are positional calls on a list, with no
  key/value map in the surface.
- malformed_input — covered: a byte list containing 256, -1 or a non-number;
  a fractional or negative offset; a fractional, negative or too-large size;
  a buffer too short for the width asked for; wrong arity.
- resource_limit — covered: `bytes.create(16777217)` is refused naming
  16777216, so the buffer size a program chooses cannot be an unbounded
  allocation; every read and write is bounded by the existing list's length.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 853 passed, 0 failed |
| cargo test --test bytes_pack_test | 6 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| cargo test --test stdlib_module_docs_test | 90 passed, 0 failed |
| cargo test --test stdlib_module_names_test | 22 passed, 0 failed |
| cargo test --test stdlib_modules_test | 136 passed, 0 failed |
| cargo test --test stdlib_gap_survey_test | 6 passed, 0 failed |
| cargo test --test capability_test | 19 passed, 0 failed |
| cargo test --test stdlib_profile_test | 19 passed, 0 failed |
| cargo test --test wasm_test | 64 passed, 0 failed |
| cargo test --test collections_test | 49 passed, 0 failed |
| cargo test --test numeric_edge_test | 23 passed, 0 failed |
| cargo test --test text_utilities_test | 25 passed, 0 failed |
| cargo test --test text_length_characters_test | 18 passed, 0 failed |
| cargo test --test method_map_test | 14 passed, 0 failed |
| cargo test --test handout_claims_test | 7 passed, 0 failed |
| cargo test --test libraries_policy_test | 6 passed, 0 failed |
| cargo test --test unreviewed_work_ack_test | 32 passed, 0 failed |
| cargo test --test repl_module_completion_test | 2 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-167" | PREFLIGHT CLEAN |

`cargo test --all-targets` was not run locally (the dispatcher runs the full
gate); the targeted suites above are the ones this change touches or that walk
the builtin registry.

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
- `bytes.read_u64_*` refuses a word above 2^53 rather than answering a rounded
  number, because every Redblue number is an `f64`. A program needing the full
  64-bit range would need an exact-integer value kind, which is a language
  design question, not this module's.
- `bytes.create` caps a buffer at 16 MiB; a bytecode image or large file is read
  through `files`/`bytes.from_text` rather than one `bytes.create` call.
- A write copies the whole byte list per call (values are immutable lists).
  Building a large struct field-by-field is O(n²); a mutable buffer handle is a
  separate design question and was not invented here.
