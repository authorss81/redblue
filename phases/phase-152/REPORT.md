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
| src/value.rs | +~360 | `SmallString` (inline up to 24 UTF-8 bytes) and `SmallList` (inline up to 4 items), with slice/`str` views, equality, ordering, hashing, push/spill and `pop_last`. `ValueKind::Text`/`List` now hold them; `Value::Text`/`List` accept `Into`; `append` uses `SmallList::push`. |
| src/bytecode/vm.rs | small | Loop sequences and pending map/filter/reduce calls hold `SmallList`; text keys take owned `String` at insertion. |
| src/runtime.rs | small | List builtins use `SmallList::to_vec`/`push`; text format arms produce `String`. |
| src/cli.rs, src/interpreter.rs | small | Text taken out of a value is copied to `String` at the boundary. |
| src/repl/mod.rs, src/repl/weight.rs | small | Nested-drop helper uses `pop_last`; cycle identity uses `SmallList::identity`. |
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
| edge_small_list_construction_skips_the_storage_allocation | allocation boundary (1 vs 2) |
| edge_indexing_an_inline_list_out_of_bounds_is_a_clean_error | out_of_bounds: failure is a clean Runtime error |

## Mandatory edge-case matrix
- empty — covered (empty text and empty list in the boundary tests).
- singleton — covered (list length 1; one-byte string).
- boundary — covered (23/24/25 text bytes; 4/5 list items).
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
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 804 passed, 0 failed |
| cargo test --test phase_152_small_value_test | 7 passed, 0 failed |
| cargo test --test {collections,index_bounds,text_utilities,phase_149_allocation,phase_149_value_size,bytecode_vm,bytecode,differential}_test | all pass (49+8+25+2+19+86+51+85) |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-152 | PREFLIGHT CLEAN |

## Invariants touched
- None. Text still compares/slices as UTF-8 `str`; lists still compare and
  mutate with copy-on-write; `Value` remains one machine word and `ValueKind`
  keeps the same variants.

## Known gaps / follow-ups
- `SmallString::as_str` uses `expect` on bytes that are only ever copied from
  valid UTF-8; it is unreachable by construction.
- `SmallList` fills unused inline slots with a cached `nothing` handle so the
  inline array is always initialized; the unused slots hold only refcounts.
