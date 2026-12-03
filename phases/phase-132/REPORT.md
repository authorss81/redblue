# Phase 132 — Accept newlines inside list and record literals

## What changed
| File | Lines | What |
|---|---|---|
| src/parser.rs | +67 −18 | list and record literals skip newlines after the opener, after a comma, and before the closer; missing commas now fail instead of silently starting the next item |
| docs/GRAMMAR.md | +11 −8 | `list_literal` / `record_literal` document the accepted newline positions; the one-line-only note is gone |
| tests/multiline_literals_test.rs | +156 | 7 new tests covering both engines, failures, nesting, CRLF, comments and formatter idempotence |

## Tests added
| Test | Edge class covered |
|---|---|
| multiline_list_and_record_literals_run_on_both_engines | singleton / both engines / trailing comma |
| edge_empty_literals_span_lines | empty |
| edge_single_field_trailing_comma_and_nesting | singleton / nesting_recursion / trailing comma |
| edge_crlf_and_a_comment_after_the_opening_bracket | malformed_input (CRLF) / comment after opener |
| edge_a_missing_comma_or_a_newline_mid_expression_is_refused | malformed_input / asserts a failure |
| edge_unclosed_multiline_literals_are_positioned_parser_errors | malformed_input / asserts a failure |
| edge_multiline_literals_format_idempotently_and_still_parse | boundary / formatter round-trip |

## Test-requirement matrix
| Row | Status |
|---|---|
| empty | covered (`edge_empty_literals_span_lines`) |
| singleton | covered (single field in `edge_single_field_trailing_comma_and_nesting`) |
| boundary | covered (trailing comma and formatter round-trip) |
| out_of_bounds | N/A — literal parsing has no index or length operation |
| type_mismatch | N/A — the parser does not type-check literal items |
| numeric_boundary | N/A — no arithmetic is added or changed |
| unicode | N/A — lexer text handling is unchanged; literals contain ordinary expressions |
| nesting_recursion | covered (list of lists/records across lines) |
| duplicate_missing_keys | covered for missing separators (`edge_a_missing_comma...`); duplicate keys are existing record semantics, unchanged |
| malformed_input | covered (missing comma, mid-expression newline, unclosed literal, CRLF) |
| resource_limit | N/A — nesting still spends the existing `enter_nesting` budget; no new recursion path |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 733 passed, 0 failed |
| cargo test --test multiline_literals_test | 7 passed, 0 failed |
| cargo test --test parser_hardening_test | 23 passed, 0 failed |
| cargo test --test formatter_test | 76 passed, 0 failed |
| RBOPS_PREFLIGHT=1 rbops/verify.sh phase-132 | pass |

## Invariants touched
- None. Existing one-line literals still parse; missing-comma input that used to be
  silently accepted as two items is now a positioned `ParserError`, which is what
  the grammar already required.

## Known gaps / follow-ups
- None.
