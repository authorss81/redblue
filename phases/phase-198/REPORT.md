# Phase 198 — Support Lossless Syntax Keyword Localization Tables (`rb format --to=`)

## Reproduction (before → after)

Before the change, `rb format` had no dialect projection at all and rejected
`--to=` as an unknown flag:

```
$ cat target/tmp/hello.rb
set count to 10
if count is greater than 5 then
    say "Hello"
end
$ ./target/debug/rb format --to=spanish target/tmp/hello.rb
Error: rb format does not take --to=spanish
exit=1
```

After the change the same file projects into Spanish, and `--to=english` on the
projected file reproduces the canonical English bytes and the same bytecode:

```
$ ./target/debug/rb format --to=spanish hello.rb
establecer count a 10
si count > 5 entonces
    decir "Hello"
fin
$ ./target/debug/rb format --to=english spanish.rb
set count to 10
if count > 5 then
    say "Hello"
end
```

## What changed

| File | Lines | What |
|---|---|---|
| src/dialect.rs | +570 | New module: `Dialect` (English, Spanish, French, Chinese, Japanese, Hindi) with one `NAMES` table deriving `parse`/`name`/`ACCEPTED`/`index`; one keyword-spelling table `DIALECT_WORDS` keyed by the canonical word; `word` (forward lookup), `keyword` (reverse lookup the lexer uses); `project` (rewrites only keyword token spans of canonical text, refusing identifiers that would read back as a dialect keyword and failing on a span or keyword spelling it cannot resolve); `translate` (formats dialect source into canonical then projects); `detect` (does not short-circuit on canonical keywords: a dialect candidate carries a spelling of its own, strong evidence is a non-canonical statement-opening keyword not followed by `(` and is parsed before English, while weak evidence such as a French `module ... fin` or a call-shaped `decir(1)` is tried only when English does not parse, so `say nada`, `set x to nada`, bare `nada`, `esto + 1`, `esto.nombre`, `decir(1)` and `module Foo ... fin` are all classified correctly; picks the candidate that recognises the most keywords, then the most own spellings, ties to the earlier dialect); `SourceCursor` maps (line, column) → byte offset in one forward pass. |
| src/lexer.rs | +24 −4 | `Lexer::with_dialect`, `Lexer::tokenize_in`; `keyword` falls back to `dialect::keyword` only after the canonical `KEYWORDS` table misses, so canonical spelling always wins and English programs are unchanged. |
| src/formatter.rs | +18 −1 | `Formatter::input_dialect` + `with_input_dialect`; `format` tokenizes in that dialect so a dialect program parses to the canonical tree and formats to canonical English. |
| src/lib.rs | +116 −24 | `pub mod dialect`; `format_args` now parses `--to=<dialect>`/`--from=<dialect>` (and their spaced forms) in any order alongside `--style`/`--check`; `parse_dialect` rejects unknown names listing the supported set; `format_command` detects the input dialect when `--from` is absent; help text mentions `--to`/`--from`. |
| tests/dialect_test.rs | +690 | 16 tests covering every dialect's round trip to identical canonical text and bytecode, string literals, comments/symbols, empty input, nesting/multi-word keywords, colliding identifiers, `this` spellings used as English names, French `module ... fin` with canonical keywords, dialect statement words used as English calls, spaced `--to`/`--from` flags and missing-value refusals, terse style + dialect, unknown dialect, malformed dialect source, and the CLI path. |

## Tests added

| Test | Edge class covered |
|---|---|
| format_to_spanish_round_trips_to_identical_bytecode | singleton / success path (one block projected to Spanish, back to canonical text and bytecode) |
| every_dialect_round_trips_to_identical_bytecode | boundary (all five non-English dialects: projection, detection, canonical text, bytecode, idempotence) |
| edge_translated_keywords_inside_string_literals_stay_untouched | unicode / malformed_input (Spanish/Chinese keywords inside string literals untouched, literal containing English keyword words unchanged) |
| edge_empty_source_projects_losslessly | empty (zero-length program in every dialect) |
| edge_comments_and_symbols_are_untouched | boundary (comments mentioning keywords survive verbatim; `%` symbol kept, `==` formatted to `is` then projected to `es`) |
| nested_blocks_and_multiword_keywords_round_trip | nesting_recursion (nested `try`/`if`/`repeat`/`catch`/`finally`, `give back`, `might fail`, function declaration) |
| edge_identifier_colliding_with_a_dialect_word_is_rejected | duplicate_missing_keys (an English name `a` is Spanish `to`; the projection refuses rather than rewriting the name into a keyword) |
| edge_canonical_english_is_never_detected_as_a_dialect | type_mismatch / boundary (asserts `detect` returns English and `rb format` keeps the bytes for every dialect spelling of `yes`/`no`/`nothing` used as an English name: `say nada`, `set x to nada`, `rien`, `vrai`, `faux`, CJK and Devanagari forms) |
| edge_english_name_esto_is_not_spanish | type_mismatch / boundary (asserts `detect` returns English and `rb format` keeps the bytes for every dialect spelling of `this` used as an English name — `esto`, `ceci`, `这个`, `これ`, `यह` — in `x + 1`, `x.nombre` and bare form; also asserts a Spanish program with `establecer` still detects as Spanish) |
| edge_french_module_with_canonical_keyword_is_french | boundary (a French `module Foo ... fin` program containing the canonical `module` keyword still detects as French and translates back to canonical English; Spanish containing canonical `no` still detects as Spanish) |
| edge_dialect_statement_word_as_english_call_is_not_rewritten | type_mismatch / boundary (canonical English calls `decir(1)`, `imprimir(1)`, `para(5)` detect as English and `rb format` leaves their bytes unchanged) |
| cli_spaced_dialect_flags_and_missing_value | malformed_input / boundary (spaced `--to spanish` and `--from spanish --to english` round-trip through the CLI; `--to` and `--from` with no following value exit non-zero and name the missing value) |
| cli_terse_style_projects_to_a_dialect | boundary / type_mismatch (CLI `--style=terse --to=spanish` keeps terse `let`/`ret` while projecting `say`→`decir` and `end`→`fin`; `--style=terse --from=spanish --to=english` round-trips to canonical terse bytes; `--check` on the terse dialect file succeeds) |
| edge_unknown_dialect_is_rejected_listing_supported_dialects | type_mismatch (asserts a failure: unknown `--to=klingon` exits non-zero and names every supported dialect) |
| malformed_dialect_source_is_rejected | malformed_input (asserts a failure: unclosed Spanish block refused with a parse error, both via `translate` and via the CLI) |
| cli_formats_to_a_dialect_and_back_to_canonical_english | boundary (CLI `--to=spanish`, `--to=english` with detection, `--check` on a dialect file) |
| dialect::tests::edge_every_keyword_has_a_spelling_in_every_dialect | duplicate_missing_keys (unit test: every `KEYWORDS` entry has a `DIALECT_WORDS` row in every non-English dialect, so `project` never hits its unresolved-keyword error) |
| dialect::tests::edge_every_dialect_is_named_once_and_parses_back_to_itself | boundary (unit test: `Dialect::NAMES` lists each variant once; `ACCEPTED`, `parse`, `name` and `index` agree) |

Edge-matrix rows:

- empty — covered (`edge_empty_source_projects_losslessly`)
- singleton — covered (`format_to_spanish_round_trips_to_identical_bytecode`)
- boundary — covered (`every_dialect_round_trips_to_identical_bytecode`, `edge_comments_and_symbols_are_untouched`)
- out_of_bounds — N/A for user input: the formatter and projection do not index user-controlled containers, and a token span the position index cannot resolve is now a named `Err` rather than a silently partial projection
- type_mismatch — covered (`edge_unknown_dialect_is_rejected_listing_supported_dialects` — a string that names no dialect is refused)
- numeric_boundary — N/A: numbers are copied verbatim and never re-formatted by the projection
- unicode — covered (`edge_translated_keywords_inside_string_literals_stay_untouched`; CJK and Devanagari keywords in every dialect table)
- nesting_recursion — covered (`nested_blocks_and_multiword_keywords_round_trip`)
- duplicate_missing_keys — covered (`edge_identifier_colliding_with_a_dialect_word_is_rejected` — a name that collides with a dialect keyword)
- malformed_input — covered (`malformed_dialect_source_is_rejected`, plus unterminated/missing `end` paths through the parser)
- resource_limit — covered: `project` and `detect` both map token positions with `SourceCursor`, a forward-only cursor over tokens in source order, so every character is consumed at most once (O(n) total, including on a single long line). Candidates are parsed in descending evidence order and stop at the first that parses.

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 966 passed, 0 failed |
| cargo test --test dialect_test | 16 passed, 0 failed |
| cargo test --test formatter_test | 77 passed, 0 failed |
| cargo test --test terse_style_test | 34 passed, 0 failed |
| cargo test --test terse_function_test | 10 passed, 0 failed |
| cargo test --test keyword_reservation_test | 50 passed, 0 failed |
| cargo test --test lexer_robustness_test | 16 passed, 0 failed |
| cargo test --test comparison_lex_test | 19 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-198 | PREFLIGHT CLEAN (manifest, report, diff hygiene, src/ touched, failure-asserting test 4, quota 10 rust, edge tests 5, no skips) |

## Invariants touched

- No language keyword was added, removed or re-spelled in canonical English: `KEYWORDS` is unchanged, and canonical spelling wins ahead of any dialect word in `Lexer::keyword`.
- `.rb` extension, `end`-terminated blocks, `set ... to`, `say`, `Value` variants and `Error` variants are unchanged.
- `rb format` without `--to`/`--from` keeps a canonical English program English: `detect` never short-circuits on canonical keyword presence, so a French `module ... fin` is still French, but strong dialect evidence (a non-canonical **statement-opening** keyword not followed by `(`) is parsed before English, while weak evidence (a non-opening spelling such as `fin`, or an opening spelling followed by `(` such as `decir(1)`) is accepted only when English does not parse. A keyword that is a complete expression on its own — `yes`/`no`/`nothing` or `this` — is a valid English variable name (`say nada`, `set x to nada`, bare `nada`, `esto + 1`, `esto.nombre`), so it is not sufficient evidence on its own and is never reinterpreted. `--from=<dialect>` always overrides detection.
- `project` and every dialect token in canonical text: a keyword token with no `DIALECT_WORDS` spelling is a named `Err` rather than a silent skip, and the unit test iterates `KEYWORDS` against `word(w, d).is_some()` for every dialect so a future keyword cannot quietly break losslessness.
- `Dialect` spellings come from one `NAMES` table: `ACCEPTED`, `parse`, `name` and `index` are all derived from it.

## Known gaps / follow-ups

- Comparison phrases (`greater than`, `less than`) are contextual identifier pairs, not keywords in `KEYWORDS`, so they are not projected; only the keyword table is localised. This matches the finding's scope (keyword table mapping) and leaves comparison-word localisation for a future phase.
- Detecting the input dialect of a dialect program that uses no keywords (e.g. only `say`? no — a program with zero keywords is identical under every dialect and resolves to English) cannot distinguish dialects that spell nothing; this is by construction lossless.
