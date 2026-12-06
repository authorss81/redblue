# Phase 141 — Add REPL History Ghost Auto-Suggestions & Bracket Highlights

## What changed
| File | Lines | What |
|---|---|---|
| src/repl/editor.rs | +153 −2 | `SessionCompleter::history_hint` suggests the rest of the newest matching history line; `Hinter::hint` combines it with signature hints; `Highlighter::highlight_hint` paints it dim; `EditSource::inline_hint` / `painted_hint` expose both to tests. |
| src/repl/highlight.rs | +541 −11 | Added `delimiter_spans` / `delimiter_pairs` matcher (ignores brackets in strings and comments, reports byte offsets), painted matched delimiters dim and unmatched ones as errors, and added the edge tests. Round 2 made the matcher interpolation-aware and overlaid delimiter paint over the string run. Round 3 restored the long-standing `!!`-as-comment reading alongside the marker positions. |

## Tests added
| Test | Edge class covered |
|---|---|
| a_typed_prefix_shows_the_rest_of_the_newest_matching_history_line | boundary — newest of several matching lines is chosen deterministically |
| the_history_ghost_is_painted_dim | boundary — the ghost is the dim paint of the text |
| edge_history_ghost_handles_empty_history_unicode_and_exact_prefix | empty / unicode — empty history, exact match, Unicode byte boundary |
| an_exact_newest_match_suppresses_an_older_longer_prefix | boundary — an older longer line sharing the prefix does not override a newer exact match |
| a_matching_pair_of_delimiters_comes_back_with_its_offsets | singleton — one outer/inner pair at known offsets |
| braces_are_delimiters_like_parens_and_brackets | nesting_recursion — `{`, `}`, and nested `{ [ ( ) ] }` are matched/reported |
| braces_are_painted_dim_when_matched_and_errors_when_not | boundary — matched braces are dim, an unclosed `{` and a stray `}` are error-coloured |
| edge_brackets_inside_strings_and_comments_are_not_delimiters | malformed_input — quotes and `//` contain brackets that must not count |
| edge_delimiter_offsets_are_byte_offsets_after_a_wide_character | unicode — a two-byte `é` does not shift the span |
| edge_unmatched_and_mismatched_delimiters_are_reported | out_of_bounds / malformed_input — unmatched open/close and `([)]` are errors, reporting the mismatched closer |
| matched_delimiters_are_dim_and_unmatched_ones_are_errors | boundary — matched spans are dim, unmatched spans are error-coloured |
| braces_inside_text_open_code_for_the_brackets_inside_them | nesting_recursion — `{…}` inside text is interpolation, so its own braces and inner brackets count |
| interpolation_brackets_are_painted_over_the_string_run | boundary — interpolation delimiters paint over the enclosing string token |
| a_mismatched_line_paints_every_delimiter_as_an_error | malformed_input — no delimiter on `([)]` is painted as a valid match |
| a_rejected_line_with_a_delimiter_stays_plain | malformed_input — a non-lexing line keeps the plain-on-reject rule even with an unmatched `(` |
| edge_history_ghost_requires_the_prefix_to_start_the_line | boundary — a suffix of a history line is not a prefix |
| edge_history_ghost_walks_past_a_newer_non_matching_line | boundary — a newer non-matching entry does not stop the search |
| edge_two_bangs_still_mark_the_rest_of_the_line_as_a_comment | malformed_input — a user-typed `!!` still ends the line as a comment |
| edge_a_close_without_an_open_is_an_unmatched_close_error | out_of_bounds — a stray closer is a clean `DelimiterError`, asserted as `Err` |
| edge_an_escaped_quote_keeps_brackets_after_it_inside_the_text | malformed_input — a bracket after an escaped quote is still text |

## Edge-case matrix
- empty — covered: `edge_history_ghost_handles_empty_history_unicode_and_exact_prefix` (empty history), `edge_unmatched_and_mismatched_delimiters_are_reported` (no delimiters).
- singleton — covered: `a_matching_pair_of_delimiters_comes_back_with_its_offsets`.
- boundary — covered: newest matching history line, exact-prefix suppression, cursor not at end.
- out_of_bounds — covered: unmatched open/close delimiters are a clean `DelimiterError`, never a panic.
- type_mismatch — N/A: both features take only `&str`; no heterogeneous input.
- numeric_boundary — N/A: no arithmetic or numeric input is involved.
- unicode — covered: history suffix begins at an `é` byte boundary; delimiter offsets tested after `é`.
- nesting_recursion — covered: `(a [b])` nests a `[]` pair inside a `()` pair; `{ [ ( ) ] }` nests all three delimiter kinds.
- duplicate_missing_keys — N/A: no keyed containers are involved.
- malformed_input — covered: mismatched `([)]` reports the closer where the mismatch happens, a stray closer, an unclosed `{`, and brackets inside quotes/comments.
- resource_limit — N/A: the scan is one linear pass with no allocation beyond the two result vectors.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 804 passed, 0 failed |
| verify.sh report-honesty baseline | 948 passed, 0 failed |
| cargo test --test repl_test | 123 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-141" | PREFLIGHT CLEAN (diff checks pass; it read the stale parent REPORT and warned that 799 under-claims its 948) |

Full `cargo test --all-targets` was not re-run locally per the pipeline instruction; the dispatcher runs the full `verify.sh` suite after the phase.

## Review round 3 (resume)
- The previous attempt's marker-only comment detection dropped the pre-existing guarantee that two adjacent `!` tokens are a comment. `runs` now takes the earliest of the `//` marker position and an adjacent-`Not` pair, so both `//` and a user-typed `!!` colour the rest of the line while a `//` inside a string stays text.
- Corrected the marker assertion in `the_marked_line_is_the_same_length_so_every_column_still_lands`: the two rewrites begin at character indices 17 and 32 of `set url to "http://example.com" // where`.
- Added the five tests above, including the failure-asserting `edge_a_close_without_an_open_is_an_unmatched_close_error`.

## Review round 2
- Interpolation is now code in the delimiter scan: an unescaped `{` with a matching `}` inside a text literal enters code mode, so brackets written in `"{…}"` are matched or flagged. An unmatched `{` stays ordinary text, mirroring the parser's `unmatched_opens` rule.
- Delimiter paint is overlaid on the token paint, so a bracket inside the string token still shows.
- A line with any mismatch paints every delimiter as an error; the out-of-order `([)]` no longer shows a dim "matched" inner pair on an invalid line.
- The plain-on-lexer-reject rule is unchanged and now pinned by a test that includes an unmatched `(` on an unterminated string.

## Invariants touched
- None of the language invariants (`.rb`, `end`, `set`, `say`, `Value`, `Error`) changed.
- The REPL now draws inline history ghosts and delimiter highlights; nothing changes the bytes a piped session sees when colour is off.

## Known gaps / follow-ups
- None.
