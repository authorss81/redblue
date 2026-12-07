# Phase 152 — Inline Small Strings & Lists on Value/VM Stacks

## Finding reproduced
Before the change `ValueKind::Text` owned a `String` and `ValueKind::List`
owned a `Shared<Vec<Value>>`, so even `Value::Text("redblue")` and
`Value::list(vec![...])` with a handful of items performed a second heap
allocation for the payload on top of the `Arc<ValueKind>` handle. The new
allocation tests measure that second allocation: a short string/list now costs
one allocation (the handle) instead of two.

## What changed
| File | Lines | What |
|---|---|---|
| src/value.rs | +~475 | `SmallString` (inline up to 24 UTF-8 bytes) and `SmallList` (inline up to 2 items, the most that fits the same 24-byte slot), with slice/`str` views, equality, ordering, hashing, push/spill and `pop_last`. `ValueKind::Text`/`List` now hold them; `Value::Text`/`List` accept `Into`; `append` uses `SmallList::push`. |
| src/bytecode/vm.rs | small | Loop sequences and pending map/filter/reduce calls hold `SmallList`; text keys take owned `String` at insertion. |
| src/runtime.rs | small | List builtins use `SmallList::to_vec`/`push`; text format arms produce `String`. |
| src/cli.rs, src/interpreter.rs | small | Text taken out of a value is copied to `String` at the boundary. |
| src/repl/mod.rs, src/repl/weight.rs | small | Nested-drop helper uses `pop_last`; cycle identity uses `SmallList::identity`. |
| NATIVE.md, src/bytecode/format.rs | citation lines | Refresh the four `src/bytecode/vm.rs` source citations (`BytecodeVm` 846→843, `run` 1308→1305, `charge_step` 1541→1538, `call_function` 4254→4279) and `src/runtime.rs` `builtin` 3432→3434 after the vm.rs edits above shifted them; the pinned citation test now matches the current source. |
| tests/phase_152_small_value_test.rs | +new | Boundary, Unicode, spill, mutation-isolation, allocation and failure tests. |
| tests/{collections,common/vm,else_if,time_builtin,unless} | small | Adapt text extraction to `SmallString` (no assertions weakened). |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_small_string_boundary_23_24_25_bytes | empty / boundary 23/24/25 |
| edge_small_string_multibyte_emoji_keeps_utf8_boundaries | unicode (emoji, CJK, byte vs char length) |
| edge_small_list_boundary_and_spill_preserve_order | empty / singleton / boundary / spill |
| edge_shared_mutation_isolation_inline_and_heap | resource/state: copy-on-write isolation, both storage kinds |
| edge_short_text_construction_skips_the_string_buffer_allocation | allocation boundary (1 vs 2) |
| edge_small_list_construction_skips_the_storage_allocation | allocation boundary: literal iterator path (1) vs pre-phase `Vec` + shared storage (3) |
| edge_indexing_an_inline_list_out_of_bounds_is_a_clean_error | out_of_bounds: failure is a clean Runtime error |
| edge_value_kind_keeps_the_pre_phase_footprint | size: one-word `Value` on every target; on 64-bit `ValueKind` 32 B, `Value` 8 B, both payloads 24 B |
| edge_inline_list_identity_is_keyed_on_the_owning_value_kind | identity: an inline list is keyed on its owning `ValueKind`, stable across handle clones and distinct per value |
| edge_small_string_push_and_concat_spill_at_25_bytes | push/concat boundary: inline at 24 bytes, heap at 25 |
| edge_small_list_push_pop_round_trip_across_boundary | push spill and pop-to-empty order |

## Mandatory edge-case matrix
- empty — covered (empty text and empty list in the boundary tests).
- singleton — covered (list length 1; one-byte string).
- boundary — covered (23/24/25 text bytes; 2/3 list items).
- out_of_bounds — covered (inline list index `2` is a Runtime error).
- type_mismatch — covered (long vs inline equality across storage; text/list variants unchanged).
- numeric_boundary — N/A: this phase changes storage, not numeric semantics.
- unicode — covered (4-byte emoji at exact inline capacity, CJK, prefix slicing).
- nesting_recursion — N/A: values still live behind the one-word `Arc` handle; no new recursion path. The existing deep drop helper was adapted to `pop_last`.
- duplicate_missing_keys — N/A: records are untouched.
- malformed_input — N/A: lexer/parser input paths are untouched; a non-UTF-8 byte path never reaches `SmallString` (it is built only from `&str`/`String`).
- resource_limit — covered by the allocation assertions (the thing this phase changes).

## Gates
| Gate | Result |
|---|---|
| cargo test (full suite via rbops/verify.sh) | 3815 passed, 0 failed |
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 804 passed, 0 failed |
| cargo test --test phase_152_small_value_test | 11 passed, 0 failed |
| cargo test --test {collections,index_bounds,text_utilities,phase_149_allocation,phase_149_value_size,bytecode_vm,bytecode,differential}_test | all pass (49+8+25+2+19+86+51+85) |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-152 | PREFLIGHT CLEAN |

## Invariants touched
- `ValueKind` stays 32 bytes: the inline payloads share a 24-byte union slot,
  so scalars do not grow. `Value` remains one machine word and `ValueKind`
  keeps the same variants. Text still compares/slices as UTF-8 `str`; lists
  still compare and mutate with copy-on-write.

## Known gaps / follow-ups
- `SmallString::as_str` trusts the constructors that only copy valid UTF-8:
  release builds use `str::from_utf8_unchecked`, and a `debug_assert!` validates
  the invariant in debug builds so the core accessor has no abort path.
- `SmallList` initializes only the live inline slots; the unused slots are
  `MaybeUninit` padding, so a short list never clones a placeholder `Value` or
  spends atomic refcount traffic on an empty slot.
- Inline list capacity is two so the payload fits the same 24-byte slot as a
  short string. Three- and four-item lists stay heap-backed, as they were
  before the phase, and pay a small marker branch (measured 2–6% slower on
  four-item-list microbenchmarks). See `docs/PERFORMANCE_HISTORY.md`.
- **De-scope / go–no-go**: the original Phase 152 target was inline lists of up
  to four elements with a 20%–35% wall-clock speedup. Four items would grow
  `ValueKind` to 40 bytes and tax every scalar, and the measured result is near
  parity (0.94×–1.01×) rather than a speedup, so the target is explicitly
  de-scoped. The phase is kept because it removes a real second allocation for
  short text and zero-to-two-item lists (pinned by the allocation tests) without
  growing the scalar footprint; four-item inlining is deferred until a smaller
  scalar handle makes it free. See `docs/FUTURE_ROADMAP_AND_DEFERRED.md` and
  `docs/PERFORMANCE_HISTORY.md`.
