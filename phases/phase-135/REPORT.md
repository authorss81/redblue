# Phase 135 — Add `keys` and `values` so a record can be enumerated

## What changed

| File | Lines | What |
|---|---|---|
| src/runtime.rs | +22 | `keys(record)` and `values(record)` answer insertion-ordered lists; a non-record is a catchable `RuntimeError` naming the function and the offending type |
| src/stdlib.rs | +12 | registered both names in `builtins()` and `BUILTIN_NAMES`, with `BUILTIN_SIGNATURES` shapes |
| SPEC.md | +12 | documented both calls under § list and their insertion-order contract |
| README.md | +8 | documented both calls under § List |
| SURVEY.md | re-anchored | rank 3 marked closed by phase-135; registry count 164 → 166 and line citations re-anchored |
| tests/record_keys_values_test.rs | new | six tests covering order, empty/singleton, type refusal, JSON duplicates, nested/keyword-like fields and Unicode |
| tests/stdlib_module_docs_test.rs | +2 | added `keys` and `values` to the answerable-builtin table |
| tests/doc_blocks_*.txt | re-anchored | SPEC.md block line numbers shifted by the documentation edit |

## Tests added

| Test | Edge class covered |
|---|---|
| edge_keys_and_values_keep_insertion_order | boundary / out-of-alphabetical-order insertion |
| edge_empty_and_singleton_records_answer_empty_and_one_element_lists | empty, singleton, boundary |
| edge_non_record_is_refused_by_name_and_offending_type | type_mismatch, failure is produced |
| edge_nested_record_values_and_keyword_like_field_names | nesting, duplicate/missing keys, keyword-like fields |
| json_parsed_record_enumerates_and_duplicate_key_keeps_last | duplicate keys, malformed-input-adjacent JSON parsing |
| edge_unicode_keys_and_values_round_trip | unicode |

## Edge-case matrix

| Row | Status |
|---|---|
| empty | covered — `keys({})` and `values({})` answer `[]` |
| singleton | covered — one-field record answers one key and one value |
| boundary | covered — `length(keys({a: 1, b: 2}))` is `2` |
| out_of_bounds | N/A — neither builtin takes an index or a length |
| type_mismatch | covered — number, text, list and nothing are refused by name and type |
| numeric_boundary | N/A — neither builtin performs arithmetic |
| unicode | covered — CJK and accented field names round-trip |
| nesting_recursion | covered — nested record values; recursion is N/A because enumeration does not recurse |
| duplicate_missing_keys | covered — duplicate JSON key keeps one key and the last value; missing keys cannot occur because enumeration returns exactly the fields present |
| malformed_input | N/A — the builtins take a value, not text to parse; malformed JSON remains `json.parse`'s refusal |
| resource_limit | N/A — the result is bounded by the record's own field count |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 734 passed, 0 failed |
| cargo test --test record_keys_values_test | 6 passed, 0 failed |
| cargo test --test stdlib_module_docs_test | 90 passed, 0 failed |
| cargo test --test stdlib_module_names_test | 22 passed, 0 failed |
| cargo test --test stdlib_gap_survey_test | 6 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| cargo test --test numeric_edge_test | 23 passed, 0 failed |
| cargo test --test text_length_characters_test | 18 passed, 0 failed |
| cargo test --test stdlib_modules_test | 136 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-135 | preflight clean; full gate runs after stop |

## Invariants touched

- None. `length` still answers only a list or text and still refuses a record with `length requires a list or text`.

## Known gaps / follow-ups

- `for each` directly over a record is still silent (zero iterations, exit 0). This phase adds the supported spelling `for each key in keys(r)` but does not change the loop's record behaviour, which remains recorded in `phases/phase-090/FINDINGS.md`.
