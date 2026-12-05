# Phase 146 — Compiler Diagnostic Source Spans & Suggestion Underlines

## Finding re-verification

The finding cited `src/error.rs` and `src/suggest.rs` for "single-line errors
without rustc-style multi-line source snippets and `^^^^` underline carets".
Two gaps reproduced. Parser diagnostics offered no suggestions, and every
single-line diagnostic drew exactly one caret because a span never carried the
width of the token it named. Both are fixed: a token now records its exclusive
end column, `Span::between` carries that range, and `Error::render` draws one
caret per terminal cell the token covers — so a two-character token gets `^^`
and a wide UTF-8 character before it still leaves the underline aligned. The
analyzer already appended `did you mean '...'?`; the parser now does too.

Before this phase the parser half read:

```
$ printf 'set x ot 1\n' > target/tmp/typo_to.rb
$ ./target/debug/rb run target/tmp/typo_to.rb
Error: ParserError: Expected 'to' but got Identifier("ot")
  --> target/tmp/typo_to.rb:1:7
1 | set x ot 1
  |       ^
```

The parser leaked the internal `TokenKind` and offered no correction. Only the
analyzer called `suggest::did_you_mean`.

## What changed
| File | Lines | What |
|---|---|---|
| src/error.rs | +53 −5 | `Span::between` carries a token's exclusive end column; `render_single` repeats `^` across every cell the span covers, still clamped to the drawn line and measured in terminal cells |
| src/lexer.rs | +65 −10 | `Token` records `end_line`/`end_column`; every token the lexer builds is measured after it is read, and `Token::at` keeps that width when interpolation moves a token |
| src/parser.rs | +33 −2 | `Parser::expect` now measures the written word against the expected keyword and appends `; did you mean '…'?`; the found token is always named as the writer's word, so identifiers never leak as `Identifier("...")` whether or not a correction is offered |
| src/parser.rs | +11 −0 | new `written_word` helper: the keyword spelling from `Token::word`, or an identifier's own name |
| src/parser.rs | +2 −1 | `Parser::span` keeps anchoring statements at the token's start, while `Token::span` carries the measured range for diagnostics that draw the token itself |
| src/repl/mod.rs | +28 −28 | session renderings of a name now underline the whole name, matching `Error::render` |
| tests/diagnostics_test.rs | +101 −0 | five parser-suggestion tests; the rendered typo test asserts the two-character `ot` underline `^^` and the wide-UTF-8 test asserts its cell alignment |
| tests/span_test.rs | +20 −20 | span and rendering expectations now pin full-name underlines and the stray token's measured end |
| tests/repl_test.rs | +4 −4 | the prompt diagnostic asserts the full-name underline |
| tests/for_range_test.rs | +1 −1 | existing far-off `by` expectation now reads `'by'` instead of the leaked token kind |
| corpus/malformed-0042.expected | +1 −1 | recorded parser message now reads `'b'` instead of `Identifier("b")`, matching the fix |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_a_mistyped_keyword_is_named_and_suggested_in_a_parser_error | malformed input / transposition; asserts the clean `ParserError` message |
| edge_a_parser_suggestion_keeps_the_source_line_and_caret | malformed input; full rendered snippet and a two-character token underlined `^^` |
| edge_a_far_off_word_gets_no_invented_suggestion | boundary: no suggestion when the distance budget is not met; the word is still named `'by'`, not the token kind |
| edge_a_mistyped_keyword_found_as_a_keyword_is_named_and_suggested | keyword-vs-keyword path: expected `in`, wrote keyword `is`, suggests `in` |
| edge_a_parser_suggestion_underlines_wide_utf8_columns | unicode / wide UTF-8 cell alignment |

## Gates
| Gate | Result |
|---|---|
| full `cargo test --all-targets` (outer dispatcher gate) | 3587 passed, 0 failed |
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 734 passed, 0 failed |
| cargo test --test diagnostics_test | 29 passed, 0 failed |
| cargo test --test span_test | 18 passed, 0 failed |
| cargo test --test repl_test | 116 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| cargo test --test differential_test | 85 passed, 0 failed (corpus expectation updated in the same change) |
| cargo test --test for_range_test | 31 passed, 0 failed |
| targeted suites (span, constant, type_annotation, comparison_words, module_system, parser_hardening, else_if) | 151 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-146" | PREFLIGHT CLEAN (diff-based checks; no build run) |

The full-suite row records the outer dispatcher gate's run; the dispatcher
reruns it immediately after this report. The per-suite rows were run for this
change because they pin the rendered parser text and the corpus snapshot this
change touches.

## Edge-case matrix
- empty — N/A: this change adds a suggestion suffix to parser messages and a
  measured end to tokens; an empty source has neither. Covered elsewhere by
  `span_test`.
- singleton — covered: a one-cell token still draws one `^`
  (`edge_a_parser_suggestion_underlines_wide_utf8_columns` before the wide
  character), and `edge_a_far_off_word_gets_no_invented_suggestion` pins the
  one-candidate/no-candidate boundary of the suggestion.
- boundary — covered: the far-off word test is the distance-budget boundary; a
  token whose measured end reaches past the drawn line is clamped to the cut
  (`edge_a_line_longer_than_the_drawing_limit...`).
- out_of_bounds — covered: both the caret start and the measured end clamp to
  `MAX_DRAWN_CELLS`, so an over-wide span cannot underline past the drawn line.
- type_mismatch — N/A: parser diagnostics are text, not runtime values.
- numeric_boundary — N/A: no numeric behaviour changes.
- unicode — covered: `edge_a_parser_suggestion_underlines_wide_utf8_columns`.
- nesting_recursion — N/A: no recursion added.
- duplicate_missing_keys — N/A: no records touched.
- malformed_input — covered: the typo reproductions and EOF paths.
- resource_limit — N/A: no new resources allocated beyond a bounded keyword list.

## Invariants touched
- `Error::{Lexer,Parser,Analyzer,Runtime,Limit,Io}` unchanged.
- `Span` keeps its four public fields; `Span::new` remains a plain position, so
  runtime and lexer diagnostics that point at one column are unchanged.
- A token that carries no measured end (`end_column == column`) draws one caret,
  so the change adds underlines without removing the single-caret rendering.
- Messages that had no near-miss keyword now name the writer's word instead of
  the internal token kind (`Expected 'to' but got 'by'`, `Expected RightParen
  but got 'b'`), so the leak is removed at every edit distance. Messages whose
  found token did not come from a word keep their previous token-kind text
  (`Expected 'to' but got Number(5.0)`), and `Expected 'end' but got Eof` is
  unchanged. The one corpus expectation that recorded the old leak was updated
  with the fix.

## Known gaps / follow-ups
- Parser suggestion is only offered when the expected token is a single keyword
  (`Lexer::word_for(kind)` is `Some`). Symbol expectations still report the
  token kind, which is correct because there is no word to suggest.
