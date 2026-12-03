# Phase 132 — Accept newlines inside list and record literals

## What changed
| File | Lines | What |
|---|---|---|
| src/parser.rs | +67 −18 | list and record literals skip newlines after the opener, after a comma, and before the closer; missing commas now fail instead of silently starting the next item, and an unclosed literal whose last item ends in a newline names the missing closer rather than a comma |
| docs/GRAMMAR.md | +11 −8 | `list_literal` / `record_literal` document the accepted newline positions; the one-line-only note is gone |
| tests/multiline_literals_test.rs | +209 | 11 tests covering both engines, failures, nesting, CRLF, comments, unicode and formatter idempotence |
| corpus/malformed-0012.expected | +1 −1 | re-recorded the unclosed-list error: `Expected RightBracket but got Eof` at `2:1`, naming the missing closer instead of a comma |
| corpus/malformed-0013.expected | +1 −1 | re-recorded the unclosed-record error: `Expected RightBrace but got Eof` at `2:1`, naming the missing closer instead of a comma |
| tests/doc_blocks_runs.txt | +7 −7 | moved the `docs/GRAMMAR.md` block keys by +3 lines after the grammar edit |
| tests/doc_blocks_fragments.txt | +2 −2 | moved the two `docs/GRAMMAR.md` fragment keys by +3 lines |
| tests/doc_blocks_known_fail.txt | +1 −1 | `SPEC.md:89` (`set person to record {…}`) now parses and fails at analysis: `Unknown variable 'record'` |
| tests/keyword_reservation_test.rs | +22 −6 | `list_literal` / `record_literal` conformance samples now pin the multiline forms and the remaining refusals; the `record`-prefix negative case tracks the new production text |
| tests/preflight_assert_failure.rs | +1 −1 | the unclosed-list refusal now expects the rule-naming fragment `between list items` instead of the generic `unexpected` |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | +2 −2 | F-REAN-01 and F-115-03 marked `[RESOLVED by phase-132]` |

## Tests added
| Test | Edge class covered |
|---|---|
| multiline_list_and_record_literals_run_on_both_engines | singleton / both engines / trailing comma |
| edge_empty_literals_span_lines | empty |
| edge_single_field_trailing_comma_and_nesting | singleton / nesting_recursion / trailing comma |
| edge_crlf_and_a_comment_after_the_opening_bracket | malformed_input (CRLF) / comment after opener |
| edge_a_missing_comma_or_a_newline_mid_expression_is_refused | malformed_input / asserts a failure |
| edge_unclosed_multiline_literals_are_positioned_parser_errors | malformed_input / asserts a failure and that the missing closer is named |
| edge_multiline_literals_format_idempotently_and_still_parse | boundary / formatter round-trip |
| edge_a_newline_before_a_comma_is_refused | malformed_input / asserts a failure |
| edge_comments_and_blank_lines_between_items_are_accepted | empty-line boundary / comments |
| edge_deeply_nested_multiline_literals | nesting_recursion |
| edge_unicode_text_across_lines | unicode |

## Test-requirement matrix
| Row | Status |
|---|---|
| empty | covered (`edge_empty_literals_span_lines`) |
| singleton | covered (single field in `edge_single_field_trailing_comma_and_nesting`) |
| boundary | covered (trailing comma and formatter round-trip) |
| out_of_bounds | N/A — literal parsing has no index or length operation |
| type_mismatch | N/A — the parser does not type-check literal items |
| numeric_boundary | N/A — no arithmetic is added or changed |
| unicode | covered (`edge_unicode_text_across_lines` — CJK, emoji and an escaped quote) |
| nesting_recursion | covered (list of lists/records across lines) |
| duplicate_missing_keys | covered for missing separators (`edge_a_missing_comma...`); duplicate keys are existing record semantics, unchanged |
| malformed_input | covered (missing comma, mid-expression newline, unclosed literal, CRLF) |
| resource_limit | N/A — nesting still spends the existing `enter_nesting` budget; no new recursion path |

## Gates
| Gate | Result |
|---|---|
| cargo test | 3485 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| cargo test --test differential_test | 85 passed, 0 failed |
| cargo test --test multiline_literals_test | 11 passed, 0 failed |
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| RBOPS_PREFLIGHT=1 rbops/verify.sh phase-132 | pass |

## Invariants touched
- None. Existing one-line literals still parse; missing-comma input that used to be
  silently accepted as two items is now a positioned `ParserError`, which is what
  the grammar already required.

## Known gaps / follow-ups
- None.
