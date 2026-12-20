# Phase 175 — Add Grapheme-Cluster Text Helpers While Preserving Scalar Indexing

## Reproduced finding
`docs/FUTURE_ROADMAP_AND_DEFERRED.md:619-622` and `src/stdlib.rs` exposed only
scalar-indexed text primitives (`length`, `text.slice`, `text.index_of`, …) and
no extended grapheme cluster helpers.

Smallest command that showed it:

```
$ ./target/debug/rb run ./target/tmp/g.rb
# program: say text.grapheme_count("e\u0301")
Error: RuntimeError: Module 'text' has no function 'grapheme_count'
```

Both `text.graphemes` and `text.grapheme_count` were absent from the module
member table, the module-only builtin table, the signature table, and the
documents.

## What changed
| File | Lines | What |
|---|---|---|
| Cargo.toml | +1 −0 | Declared `unicode-segmentation = "1.13"`, already in the dependency graph through `rustyline`, so clusters follow Unicode Extended Grapheme Cluster rules (UAX #29) rather than a hand-rolled approximation. |
| src/stdlib.rs | +2 −0 | `use unicode_segmentation::UnicodeSegmentation`. |
| src/stdlib.rs | +2 −0 | `MODULE_MEMBERS` text row lists `graphemes` and `grapheme_count`. |
| src/stdlib.rs | +2 −0 | `MODULE_ONLY_BUILTINS` lists `text_graphemes` and `text_grapheme_count`. |
| src/stdlib.rs | +18 −0 | `text_utility_builtin` implements `text_graphemes` (list of extended grapheme clusters) and `text_grapheme_count` (cluster count); a non-text argument is a catchable `RuntimeError` naming `graphemes` / `grapheme_count`. |
| src/stdlib.rs | +8 −0 | `BUILTIN_SIGNATURES` entries for `text_graphemes` and `text_grapheme_count`, so `:sighelp` answers for them. |
| src/capability.rs | +2 −0 | `PURE_BUILTINS` lists `text_graphemes` and `text_grapheme_count`; both are pure. |
| tests/text_graphemes_test.rs | +265 −0 | New suite originally six tests run through both the tree-walking and bytecode engines; three more edge tests added on resume (nine total). |
| tests/doc_blocks_runs.txt, tests/doc_blocks_fragments.txt, tests/doc_blocks_known_fail.txt | +26 −26 | Re-keyed the `SPEC.md:<line>` block anchors for the 12 lines added to the SPEC.md text example, so every ```redblue block stays classified exactly once. |
| SPEC.md | +19 −1 | Documented `text.graphemes` and `text.grapheme_count` in the Standard Library text example and prose, stating they do not change scalar `length`/`text.slice`. |
| README.md | +7 −3 | Documented both calls in the Text section. |
| SURVEY.md | +9 −6 | Updated the dotted-member count (192 → 194), the `text` member row, and re-anchored the two line citations that shifted. |

`length` and `text.slice` are unchanged and still count Unicode scalar values:
`length("e\u0301")` is 2 and `text.slice("e\u0301abc", 0, 1)` is `"e"`, while
`text.grapheme_count("e\u0301")` is 1 and `text.graphemes("e\u0301")` is
`["e\u0301"]`.

## Tests added
| Test | Edge class covered |
|---|---|
| graphemes_and_grapheme_count_join_combining_and_zwj_clusters | unicode — combining acute and ZWJ family emoji each one cluster |
| edge_empty_and_singleton_text | empty / singleton — `""` → `[]` / 0, `"a"` → `["a"]` / 1 |
| edge_mixed_rtl_and_ltr_text_segments_by_cluster | unicode — Hebrew/Arabic combining marks beside Latin, CRLF boundary |
| edge_flag_sequences_count_as_one_grapheme_each | unicode — regional-indicator flags and keycap sequences |
| scalar_length_and_slice_stay_scalar | boundary — scalar `length`/`text.slice` unchanged |
| non_text_inputs_fail_cleanly_with_runtime_error | type_mismatch / failure — numbers, lists, `nothing`, `yes` and missing args refused by name on both engines, catchable with `try … catch` |
| edge_lone_and_stacked_combining_marks | unicode — lone U+0301 is one cluster; base + two combining marks stays one cluster |
| edge_emoji_modifier_and_variation_selector_sequences | unicode — skin-tone modifier and U+FE0F variation selector stay attached to their base |
| edge_grapheme_helpers_reject_non_text_with_error_result | type_mismatch / failure — non-text arguments return `Err` from both engines |

Edge-case matrix rows:
- empty — covered (`edge_empty_and_singleton_text`)
- singleton — covered (same test)
- boundary — covered (`scalar_length_and_slice_stay_scalar`; indices are untouched)
- out_of_bounds — N/A: neither helper takes an index or slice; `text.slice` out-of-bounds is untouched and pinned by `text_slicing_search_test.rs`
- type_mismatch — covered (`non_text_inputs_fail_cleanly_with_runtime_error`, `edge_grapheme_helpers_reject_non_text_with_error_result`)
- numeric_boundary — N/A: neither helper takes a number argument
- unicode — covered (combining marks, stacked/lone marks, ZWJ emoji, RTL, flags, keycaps, emoji modifiers, variation selectors)
- nesting_recursion — N/A: pure flat string helpers with no recursion
- duplicate_missing_keys — N/A: no records/keys involved
- malformed_input — N/A: any `Value::Text` is valid input (including empty and lone marks); escapes are lexer-owned and already tested
- resource_limit — N/A: input is bounded by the existing text value; no allocation proportional to a caller-supplied count

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 879 passed, 0 failed |
| cargo test --test text_graphemes_test | 9 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-175" | PASS (preflight clean; fast-suite total from the prior gate was 1655 passed with 6 doc-block failures, now fixed) |

Targeted suites also run and green: `doc_blocks_test` (30), `text_graphemes_test` (9), `stdlib_module_names_test` (24), `stdlib_module_docs_test` (90), `stdlib_gap_survey_test` (6), `capability_test` (19), `doc_test` (20).

## Invariants touched
- None. `length` and `text.slice` still count Unicode scalar values; the new
  helpers are additive module-only text members.

## Known gaps / follow-ups
- None.
