# Phase 134 — Add character-indexed text slicing and searching

## What changed
| File | Lines | What |
|---|---|---|
| src/stdlib.rs | +150 −0 | added `text.slice`, `text.index_of`, `text.last_index_of` and `text.count` as module-only builtins; the indices and returned positions count Unicode scalar values, absent needles answer `nothing` (or `0` for `count`), and bad arguments are catchable RuntimeErrors naming the function and argument |
| src/bytecode/format.rs | +1 −1 | updated the NATIVE.md study test's hardcoded `builtins` citation after the source moved from line 527 to 531 |
| tests/text_slicing_search_test.rs | +232 −0 | six differential tests (both engines) covering Unicode slicing/searching, boundaries, refusals, inner/full ranges and multi-character needles |
| tests/stdlib_module_docs_test.rs | +24 −0 | added answerable rows for the four new module members |
| SPEC.md | +24 −1 | documented the four members, their character unit, `nothing`/`0` results and their catchable refusals |
| README.md | +5 −1 | documented the four new `text` members and the character unit |
| SURVEY.md | +17 −12 | recorded phase-134 closing rank 5 and reconciled the registry/member counts |
| NATIVE.md | +5 −5 | followed the shifted `builtins` line citation |
| tests/doc_blocks_runs.txt | 22 keys | re-anchored the 22 SPEC.md block keys that followed the new § text lines |
| tests/doc_blocks_fragments.txt | 8 keys | re-anchored the SPEC.md fragment keys after the § text block grew |
| tests/doc_blocks_known_fail.txt | 4 keys | re-anchored the SPEC.md known-failure keys after the § text block grew |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_slice_and_search_count_unicode_scalars | unicode (é, CJK, emoji), byte-boundary safety, singleton and first/last searches |
| edge_empty_one_character_and_boundary_indices | empty text, one-character text, index 0 and len, zero-length slice, absent needle, non-overlapping count |
| edge_slice_and_search_refuse_bad_arguments | asserts failures: non-text argument, non-number/fractional/negative index, past-the-end slice, empty needle |
| edge_slice_inner_and_full_character_ranges | inner slice starting at character 2, full slice of CJK/emoji text |
| edge_search_single_character_ends_and_multi_character_needle | single-character first/last positions and a multi-character needle with its start position |
| edge_search_and_huge_start_refuse_bad_arguments | non-text needle for `last_index_of`/`count` and an oversized start are refused by function and argument on both engines |

## Test-requirement matrix
| Row | Status |
|---|---|
| empty | covered — empty text searches answer `nothing`/`0`; an empty slice answers `""` |
| singleton | covered — one-character text sliced and searched at index 0 |
| boundary | covered — start 0, start at len with length 0, full slice, needle at first and last position |
| out_of_bounds | covered — start past the end and a start+length past the end are catchable errors |
| type_mismatch | covered — non-text source/needle and non-number start/length are refused by name |
| numeric_boundary | covered — negative, fractional and too-large indices are refused; `-0.0` reads as 0 by the `>= 0` rule |
| unicode | covered — `slice("héllo", 1, 2)` is `"él"`, CJK and emoji are one character each, indices are character positions |
| nesting_recursion | N/A — no recursive value or call is introduced |
| duplicate_missing_keys | N/A — no record or key access is introduced; an absent needle is covered as a missing search result |
| malformed_input | N/A — lexer/parser are unchanged; the slice/needle arguments are the runtime input and are covered above |
| resource_limit | N/A — no allocation is proportional to a caller-supplied width; slices are bounded by the text's character count |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 734 passed, 0 failed |
| cargo test --test text_slicing_search_test | 6 passed, 0 failed |
| cargo test --test stdlib_module_docs_test | 90 passed, 0 failed |
| cargo test --test stdlib_module_names_test | 22 passed, 0 failed |
| cargo test --test stdlib_gap_survey_test | 6 passed, 0 failed |
| cargo test --test libraries_policy_test | 6 passed, 0 failed |
| cargo test --test text_utilities_test | 25 passed, 0 failed |
| cargo test --test text_length_characters_test | 18 passed, 0 failed |
| cargo test --test text_split_join_test | 20 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-134 | pass (preflight clean; build checks skipped by preflight design) |

## Invariants touched
- None. The four members are module-only like `text.wrap`, so no flat builtin is
  added; `text` remains an existing module and no language syntax changes.

## Known gaps / follow-ups
- The phase prompt's definition of done says `text.last_index_of("a1b2b", "b")`
  answers `3`. `"a1b2b"` is five characters and its last `b` is at character
  index `4`; the prompt's `3` is an arithmetic slip. The implementation and test
  pin the correct character index `4`, consistent with `last_index_of` naming
  the last occurrence.
- `text.substring`, `text.repeat`, `text.chars`, `text.bytes`, `text.title` and
  `text.capitalize` remain unimplemented and stay listed in SURVEY.md rank 5.
