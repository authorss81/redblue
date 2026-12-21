# Phase 163 — Support Terse Block/Control Aliases & Canonical Dual-Style Formatter

## Review round 2 findings fix — stage-2 diagnostic parity and full terse branch coverage

- `tests/bootstrap_selfhost_test.rs::edge_terse_alias_programs_compile_identically_in_stage2`
  now exercises `let this = 1` (valid parity) and the previously untested stage-2
  refusal branches: duplicate targets (`let a, a = 1, 2`), `is`/`!=` mixed
  delimiters (`let x is 1`, `let x != 1`) and property delimiters (`let r.a to 7`).
  Every malformed case asserts its exact expected refusal message instead of the
  generic `"Error"` substring; generic punctuation refusals (`found '+'`,
  `found ','`, `found 'end of input'`) are pinned too.
- `bootstrap/compiler.rb` `token_spelling` now uses the written word for every
  identifier/keyword token and maps every remaining symbol/special token to its
  source spelling (`+`, `,`, `(`, `end of input`, `newline`, …) instead of
  leaking internal lexer kind names. `src/parser.rs` `token_spelling` mirrors the
  same source-punctuation table so stage-1 and stage-2 diagnostics agree.

## Reproduced wrong output

Before this change the parser only accepted the English assignment and return
spellings and `rb format` accepted no style option. On the pre-change binary:

```
$ printf 'to answer()\n    ret 5\nend\nsay answer()\n' > target/tmp/repro163/ret.rb
$ ./target/debug/rb run target/tmp/repro163/ret.rb
AnalyzerError: Unknown variable 'ret'; did you mean 'set'?
$ ./target/debug/rb format --style=terse target/tmp/repro163/ret.rb
...
Usage:
  rb ...
(printed help text and exited 1)
```

The `ret` form failed analysis instead of returning, and `--style=terse` was
not a format mode at all.

## Round 2 review fix — terse return of an expression that begins with `at`

`at` is both the index operator and an ordinary name, and the terse lookahead
reads `ret at <operand>` as an index on a variable called `ret`. The first
version of the terse formatter therefore changed the AST of a valid English
program. Reproduced before the fix:

```
$ printf 'to f()\n    set at to [5]\n    give back at[0]\nend\nsay f()\n' > target/tmp/repro163b/at.rb
$ ./target/debug/rb format --style=terse target/tmp/repro163b/at.rb
to f()
    let at = [5]
    ret at[0]
end
say f()
$ ./target/debug/rb run <that terse output>
Error: AnalyzerError: Unknown variable 'ret'; did you mean 'set'?
```

The same happened for `give back at(0)` (a call of a function named `at`) and
for `give back at - 1` (whose `-` is how a negative index operand begins). The
terse formatter now writes those returns as `ret (at[0])`, `ret (at(0))` and
`ret (at - 1)`: the spaced `(` is exactly what the lookahead reads as a return
operand, so the terse output parses back to the same tree, runs to the same
output and compiles to the same bytecode. `at`, `at.x`, `at + 1` and the other
shapes whose second token is not an operand start keep the bare `ret` form.
`edge_terse_return_of_at_stays_a_return` pins all of it, including the failure
of the unguarded spelling.

## Round 3 review fix — `return` in terse mode, documented adjacency, CLI escapes and aliases

- `Statement::Return` is semantically identical to `Statement::GiveBack` in the
  analyzer, interpreter and bytecode generator, so `rb format --style=terse`
  now projects both spellings to `ret`, including the `ret (at…)` guard for
  expressions beginning with `at`. English formatting still preserves `return`
  versus `give back`.
- `docs/GRAMMAR.md` §4.4 now documents the same-line adjacency rules that decide
  whether a statement-starting `ret` is the terse return or an ordinary
  expression on a variable named `ret`, covering `ret (` / `ret [`, `ret -1` /
  `ret - 1`, `ret at …`, and the expression operators that keep `ret` a variable.
- `rb format` accepts a bare `--` end-of-options marker, so a file named
  `-draft.rb` can be formatted. The unknown-style diagnostic and help text now
  derive their list from `FormatStyle::ACCEPTED`, naming all four accepted
  spellings (`english`, `canonical`, `terse`, `compact`).
- `docs/GRAMMAR.md` §4.2 now spells the multi-target terse assignment with at
  least two names and two values (`'let' identifier ',' identifier
  { ',' identifier } '=' expression ',' expression { ',' expression }`) and
  states the equal-count constraint, and adds the `let this = value` target
  alongside `let this.field = value`. The conformance spec and the grammar
  pinning test carry samples for both (`let this = 1`, plus refusals for
  `let a, b = 1` and `let a = 1, 2`).
- Added `edge_terse_ret_adjacency_survives_tabs_and_crlf`,
  `edge_terse_formats_return_keyword_as_ret_with_the_at_guard`,
  `edge_cli_format_end_of_options_accepts_dash_prefixed_file` and
  `edge_cli_format_diagnostics_and_help_name_every_accepted_style_alias`.

## Review round 2 fixes — linear lexer columns and an exact S2 corpus guard

- The bootstrap lexer no longer computes a token's column by scanning back to
  the previous line break (`column_at` ran once per token, making stage-2 lexing
  O(tokens × line length) and quadratic on a single-line generated program).
  `lex` now carries the 1-based byte column and advances it by the bytes each
  token consumed (`column_after` at `bootstrap/compiler.rb:424` resets it on a
  line break inside a token); the column values recorded on every token are
  byte-for-byte the ones `column_at` returned, so stage 2's refusal decisions
  and stage-1/stage-2 bytecode parity are unchanged, and lexing is linear in the
  source length. Verified by every `bootstrap_selfhost_test` byte-identity case
  plus the refusal and corpus tests below.
- The S2 corpus guard still walks `corpus/`, `examples/`, `modules/` and
  `bootstrap/` recursively for `.rb`, `.rbl` and `.redblue` sources, and
  `bootstrap/compiler.rb` is included (itself an S2/S3 input), but terse
  aliases are no longer excluded: stage 2 now compiles them identically to
  stage 1. The parser's recorded terse-alias lines (`src/parser.rs`
  `Parser::terse_alias_lines`) are still used by the guard boundary test so
  English statements about variables named `let` or `ret` (`ret at 0`,
  `let + 1`) are not mistaken for aliases.
  `edge_terse_alias_guard_reads_the_statement_shape_not_the_bare_word` pins that
  boundary in both directions.
- `phases/phase-163/FINDINGS.md` quotes the exact stage-2 refusal messages and
  the current line references.

## Review round 1 fixes — `this` multi-target fallback, literal `let` lookahead, stage-2 terse parity

- The terse formatter no longer emits `let this, b = 1, 2` for the English
  AST `set this, b to 1, 2`: `Parser::parse_terse_set` refuses a `this`
  multi-target, so `Statement::SetMultiple` with a `this` target now keeps the
  English `set … to` spelling even in terse mode. Its output re-parses and is
  idempotent; every other multi-target assignment still projects to `let … =`.
- `terse_let_ahead` now recognises only `Identifier(_)`/`This` (plus the
  existing `at` guard) after `let`, not literals, commas or braces. `let 5`,
  `let "text"`, `let yes`, `let nothing` therefore stay ordinary identifier
  usage instead of becoming `Expected variable name` errors.
- Terse `let`/`ret` aliases are compiled by stage 2 as well (F-163-01 resolved;
  see FINDINGS.md §1): `bootstrap/compiler.rb` mirrors the Rust lookahead and
  `parse_terse_set`/`parse_terse_ret` build the same
  `Set`/`SetProperty`/`SetMultiple`/`GiveBack` nodes as stage 1, refusing the
  malformed forms cleanly. `bootstrap_selfhost_test.rs::edge_terse_alias_programs_compile_identically_in_stage2`
  pins stage-1/stage-2 byte-identical `.rbc` output for every terse shape and
  clean refusal (no `.rbc` written) for every malformed form; no terse source
  is excluded from the S2/S3 corpus.

## What changed

| File | Lines | What |
|---|---|---|
| src/parser.rs | +530 −6 | Positional terse statement aliases: `let x = value`, `let a, b = x, y`, `let obj.field = value`, `let this = value` and `let this.field = value` build the same `Set`, `SetMultiple` and `SetProperty` nodes as `set ... to`, and `ret [expr]` builds the same `GiveBack` node as `give back [expr]`. `let`/`ret` stay ordinary identifiers outside those statement shapes. A newline after bare `ret` starts a separate statement, and `let this` refuses a comma-separated multi-target. `expect … to be …` is now also a primary expression (`Expr::Expect`) so `give back expect …` / terse `ret expect …` parses as one returned expectation (under the nesting budget). Mixed delimiters (`let x to 1`, `let x == 1`, `set x = 1`, `set x == 1`, `set x != 1`, `set x is 1`, `constant x = 1`) are clean `Error::Parser` diagnostics naming the conflicting spelling, and malformed arity/duplicate targets/empty values fail in the parser. The lookahead preserves `ret` as a function/array variable (`ret(3)`, `ret[0]`, `ret at 0`, `ret - 1`) while `ret -1`, `ret -x`, `ret !no`, spaced `ret (expr)`, `ret [items]` and bare `ret` are the terse return. The same `at` guard applies to `let`: `let at 0` and `let at at` are index expressions on the variable `let`, while `let at = 5` assigns to the variable `at`. Both `at` guards exclude `TokenKind::To` so `let at to 1` keeps its mixed-delimiter diagnostic and `ret at to 5` is not read as an index on `ret`. `Parser` also records the lines on which `parse_statement_inner` took the terse `let`/`ret` arm and exposes them as `Parser::terse_alias_lines`, so the S2 corpus guard asks the parser's own lookahead instead of guessing from the first word of a line. |
| src/parser.rs (resume stack fix) | +127 −56 | Split the block-opening statement dispatch into `parse_block_statement_inner`: `parse_statement` routes `if`/`unless`/`for`/`repeat`/`while`/`to`/`object`/`try`/`test`/`module`/`using`/`when` through this small dispatcher and only non-block statements through the giant `parse_statement_inner` frame, after one shared `BlockStarter` table (`block_starter`) both counts the nesting level and selects the arm. A recursive block body previously kept the large `parse_statement_inner` debug frame on the stack at every nesting level (about 31 KiB/level), so a 64-arm `else if` chain with `n is N` conditions overflowed a 2 MiB test-thread stack before the block-budget error could be returned; nested `when` chains had the same failure with no budget at all. The dead block arms were removed from `parse_statement_inner`. Shared `wrap_statement` preserves the `module` closing-span extension. |
| bootstrap/compiler.rb | +247 −23 | Stage-2 compiler parity for returned expectations and the terse `let`/`ret` statement aliases: `expect` is an expression-start in `is_expression_start`, `parse_primary` parses one as an `expect` node, and `compile_statement` emits the value-discard `POP` for every expression statement because `expect` now leaves one value (`nothing`) on both VMs. Records a 1-based token column (`c`) on every token, tracked incrementally by `column_after` (`lex` advances the column by the bytes each token consumed instead of rescanning the line prefix per token). `parse_statement` dispatches terse `let`/`ret` statements using the same lookahead as stage 1 (`terse_let_alias_ahead`/`terse_ret_alias_ahead`); `parse_terse_set`/`parse_terse_ret` build the same `set`/`setproperty`/`setmultiple`/`return` nodes and refuse malformed terse forms cleanly (F-163-01 resolved, FINDINGS.md §1). |
| src/analyzer.rs | +4 −1 | `Expr::Expect` now analyzes both `actual` and `expected` operands instead of discarding them, so returned or assigned expectations (`give back expect …`, `ret expect …`, `set x to expect …`) report undefined names and other analysis errors in their operands at analysis time. |
| src/bytecode/codegen.rs | +4 −9 | `expect` is an expression that leaves one value, so every valueless expression statement emits `POP` unconditionally, matching the tree-walking VM. |
| src/bytecode/vm.rs | +5 −0 | A passing `expect` comparison pushes `Value::Nothing` on the bytecode stack (mirroring the tree-walking VM), so the emitted `POP` discards a value instead of underflowing. |
| docs/GRAMMAR.md | +37 −0 | Spec updated for the new surface: §4.2 adds the terse `let … =` assignment productions (with the equal name/value count constraint and the `let this = value` target), §4.4 adds `'ret' [ expression ]` plus the same-line adjacency rules for `ret (` / `ret [`, `ret -1` / `ret - 1`, `ret at …` and the expression operators that keep `ret` a variable, and §1.3 notes that `let`/`ret` are positional aliases, not reserved keywords. |
| src/formatter.rs | +207 −20 | Added `FormatStyle::{English, Terse}` with `Default = English`, `FormatStyle::parse` accepting `english`/`canonical` and `terse`/`compact` with `FormatStyle::ACCEPTED` driving diagnostics/help, `Formatter::with_style`/`style`/`set_style`, `format_with_style` and the `format_style`/`Style` aliases. Terse output projects assignments to `let ... =`, both return spellings (`return` and `give back`) to `ret`, equality/inequality to `==`/`!=`, and unary negation/not to `-x`/`!x`, preserving comments and idempotence. A binding annotation (`set x : number to 1`) has no terse spelling, so terse mode keeps the English form for that shape rather than dropping the annotation. One English output fix is intentional and is **not** byte-identical to the old formatter: English `not` on a numeric literal now writes `not 1` instead of the old `not1` (`not1` lexes as a single identifier, so the old output did not re-parse to the same program). Every other English spelling is unchanged. Terse returns whose expression begins with the name `at` keep parentheses (`ret (at[0])`, `ret (at(0))`, `ret (at - 1)`) for both `Return` and `GiveBack`: the parser reads a bare `ret at <operand>` as an index on the variable `ret`, so without the guard the terse output silently changed the AST of a valid English program. |
| src/lib.rs | +110 −49 | Replaced the fixed-arity `rb format` arms with `format_args`, accepting `rb format [--style=english\|canonical\|terse\|compact] [--check] [--] <file>` in any flag/file order, accepting a bare `--` before a dash-prefixed filename, rejecting unknown styles/flags and missing values cleanly, deriving the diagnostic/help style list from `FormatStyle::ACCEPTED`, and comparing `--check` against the selected style. |
| tests/parser_hardening_test.rs | +110 −0 | Added `edge_deep_nested_if_with_conditions_fits_the_test_thread_stack` (parse at the 64-block budget on a 2 MiB test thread plus a clean past-budget depth error), `block_dispatcher_keeps_every_block_form_parseable` (all twelve block starters, including `for`, `using` and `when`, reachable through the new dispatcher), `edge_missing_end_for_every_block_starter_is_a_spanned_parser_error` (missing `end` is a spanned `Error::Parser` for every block starter), and `edge_when_chain_is_dispatched_through_the_block_depth_budget` (a `when` chain at the budget parses and one past it is a spanned depth error naming the block limit). |
| tests/terse_style_test.rs | +1591 −0 | 31 new Rust tests covering AST/bytecode/output equivalence, both formatting directions, idempotence, comments, identifier collisions, `let at …` index forms, `at`-rooted terse returns, `return` and returned-`expect` projection, the `at` guard, bare `ret` followed by a newline, CRLF/tab adjacency and failure assertions, `not <number>` spacing, `this` multi-target English fallback and refusal, annotated-assignment English fallback, `let`-followed-by-literal identifier usage, mixed/malformed input refusals, grammar-production pinning, `--` filenames, alias-listing diagnostics/help and real CLI invocations. |
| tests/bootstrap_selfhost_test.rs | +163 −0 | Pins stage-1/stage-2 byte-identical `.rbc` output for terse `let`/`ret` programs (`edge_terse_alias_programs_compile_identically_in_stage2`) across `let`/`let this`, `ret`, bare/negative/guarded `ret`, returned `expect`, multi-target/property/`this` assignment and English variables named `let`/`ret`; pins clean stage-2 refusal (no `.rbc`) for every malformed terse form — including duplicate targets, `is`/`!=` delimiters, property delimiters and generic punctuation — and asserts each case's exact expected refusal message; walks `corpus/`, `examples/`, `modules/` and `bootstrap/` recursively over `.rb`/`.rbl`/`.redblue`; and pins the parser-lookahead guard's statement-shape boundary (`edge_terse_alias_guard_reads_the_statement_shape_not_the_bare_word`). |
| docs/PERFORMANCE_HISTORY.md | +29 −0 | Records the stage-2 lexer column fix with same-machine before/after stage-2 timings (43.1/44.5 s → 33.2/32.7 s on a 1,205-byte single-line list) and the byte-identical `.rbc` control. |
| tests/index_words_test.rs | +1 −0 | Adds `Expect` to the expression-kind mapping now that `expect` is a primary expression. |
| tests/unreviewed_work_ack_test.rs | +1 −1 | Merge resolution keeps every HEAD acknowledgement entry while adopting the rebuilt phase-174 `ea9d693` reason from the recovery branch. |
| tests/doc_blocks_runs.txt | 7 lines re-pointed | Re-pointed the seven `docs/GRAMMAR.md` RUNS entries to the merged document's current block openings (688, 735, 740, 756, 763, 772, 787) after the merge with main's docs growth. |
| tests/doc_blocks_fragments.txt | 2 lines re-pointed | Re-pointed the two `docs/GRAMMAR.md` FRAGMENT entries to the merged document's current block openings (667, 747). |
| tests/keyword_reservation_test.rs | +119 −1, then +12 −2 | Added the `terse_assignment` conformance `Spec` for the §4.2 terse production (five accepted forms including `let this = 1`, four refused mixed-delimiter and arity-mismatch forms), raised §4.2's expected production count from 1 to 2, and added three tests pinning the documented forms, the mixed-delimiter refusals, the doctored-grammar diagnostic and the orphan-entry diagnostic. |

## Tests added

| Test | Edge class covered |
|---|---|
| terse_ret_and_let_produce_the_same_output_as_english | Happy path; output and bytecode parity with English |
| terse_operators_match_the_english_comparisons | Symbolic comparisons `>`, `!=` and branching behavior |
| edge_terse_multiple_assignment_and_property_match_english | Multiple targets and property writes; formatter round-trip |
| edge_terse_bare_ret_and_unary_operands_round_trip | Bare return, `!no`, `-1`, `ret (expr)` spacing, round-trip |
| edge_variables_named_let_and_ret_keep_working | `let`/`ret` remain usable variable names; formatter round-trip |
| edge_ret_identifier_forms_are_not_swallowed_by_the_alias | Calls `ret(3)`/`let(4)`, index `ret[0]`/`ret at 0`, subtraction `ret - 1` vs negative `ret -1`, spaced parenthesized return |
| edge_ret_tight_minus_stays_subtraction | Adjacency boundary: `ret-1` (no space before `-`) stays a subtraction of `ret`, runs to the same value, and terse formatting does not turn it into a negative return |
| edge_let_at_forms_stay_ordinary_index_expressions | `let at 0` / `let at at` stay index expressions on the variable `let` (the `ret at 0` mirror), while `let at = 5` still assigns; terse formatting parity |
| edge_let_at_guard_keeps_mixed_and_bare_forms_as_clean_errors | Failure assertion: `let at to 5` still reports `cannot be mixed` (parser, runner and formatter), and bare `let at` is a clean `Error::Parser`, never a panic or a silent split |
| edge_terse_return_of_at_stays_a_return | Failure assertion plus round-trip: bare `ret at[0]` is refused by the analyzer (`Unknown variable 'ret'`), while terse formatting emits `ret (at[0])`, `ret (at(4))`, `ret (at[0][1] + 1)` and `ret (at - 1)` with identical output and bytecode; bare `at`, `at.x` and `at + 1` keep the unparenthesised form; `ret at to 5` is a clean `Error::Parser` rather than an index on `ret` |
| edge_english_not_keeps_its_space_before_a_number | English `not 1` keeps its space (old `not1` was one identifier), terse yields `!1`, round-trip and runtime value |
| dual_style_formatter_round_trips_ast_bytecode_and_is_idempotent | Both styles, comments, format_style alias, bytecode equivalence, idempotence, English↔terse round-trip |
| edge_terse_formatter_preserves_comments_and_empty_input | Empty input, comment-only input, leading/trailing comments on `let`/`if`/`ret` |
| edge_mixed_assignment_delimiters_are_rejected_cleanly | Failure assertion: mixed `let`/`set`/`constant` delimiters, `==`, `!=`, `to`, `is` refused by parser, runner and formatter |
| edge_malformed_terse_assignment_forms_are_rejected | Failure assertion: missing value, extra values, missing RHS, duplicate target name, invalid target/value token |
| edge_formatter_with_style_reuses_formatter_without_state_leak | `Formatter::with_style`, `style`, `set_style`, reusable formatter state |
| cli_format_style_options_and_checks | Real `rb format` CLI: default, `--style=terse`, `--style=compact`, spaced `--style terse`, English/canonical, `--check` for both styles, flag after path |
| edge_cli_format_rejects_unknown_style_and_malformed_source | Failure assertions: unknown style, unknown flag, missing style value, malformed source in chosen style |
| edge_grammar_terse_productions_are_pinned_to_the_parser | Documentation contract: the published terse productions are present in `docs/GRAMMAR.md` and each documented shape parses |
| edge_terse_unary_assignment_operands_round_trip | Unary `-` and `!` operands on `let` assignments match English behavior and round-trip through terse formatting |
| edge_terse_property_targets_with_mixed_delimiters_are_rejected | Failure assertion: `let rec.field to 1`, `let this.field to 1`, `set rec.field = 1` and `set this.field = 1` are clean parser errors and formatter refusals |
| edge_terse_assignment_production_matches_its_conformance_entry | Grammar conformance: every documented `let ... =` alternative parses, mixed `let`/`set` delimiters are refused, and a doctored production literal with no exercising sample is reported |
| edge_terse_assignment_removed_from_the_document_is_reported | Failure assertion: renaming the §4.2 terse production leaves the `terse_assignment` conformance entry orphaned and is reported |
| edge_terse_assignment_refusals_hold_through_the_analyzer | Full front end: accepted terse forms survive the analyzer, malformed and mixed forms are refused |
| edge_terse_formats_return_keyword_as_ret_with_the_at_guard | `return` projects to terse `ret`, `return at[...]` keeps `ret (at[...])`, bytecode/output parity, idempotence |
| edge_terse_ret_adjacency_survives_tabs_and_crlf | CRLF and tab-indented `ret -1` vs `ret - 1` stay distinct under execution and terse formatting; dangling `ret -` is a clean `Error::Parser` |
| edge_cli_format_end_of_options_accepts_dash_prefixed_file | `rb format -- -draft.rb` accepts a dash-prefixed filename after `--` |
| edge_cli_format_diagnostics_and_help_name_every_accepted_style_alias | Unknown-style diagnostic and `rb help` list all four accepted aliases |
| edge_terse_format_keeps_annotated_assignment_english | Annotated `set x : number to 1` keeps the English spelling in terse mode, preserving the annotation, running and re-formatting idempotently |
| edge_terse_bare_ret_keeps_the_next_line_a_separate_statement | A newline after bare `ret` starts a separate statement rather than swallowing the next line as the return operand |
| edge_terse_return_of_expect_expression_round_trips_and_fails_on_mismatch | Failure assertion plus round-trip: `give back expect …` / terse `ret expect …` builds one returned expectation, a mismatch fails the run, and an `expect` value used in `set` agrees across both VMs |
| edge_give_back_expect_operands_are_analyzed | Failure assertion: undefined names in either the actual or expected operand of `give back expect …` are rejected at analysis time |
| edge_terse_ret_expect_operands_are_analyzed | Failure assertion: undefined names in either the actual or expected operand of terse `ret expect …` are rejected at analysis time |
| edge_expect_operands_of_assigned_and_bound_values_agree | Failure assertion plus positive case: undefined name in `set … to expect …` is rejected, while a returned expectation over bound names analyzes cleanly |
| edge_terse_this_multi_target_is_rejected | Failure assertion: `let this, b = 1, 2` is a clean parser error; `let this = value` remains valid |
| edge_terse_formats_this_multi_target_with_english_spelling_and_reparses | `set this, b to 1, 2` formats with English spelling in terse mode, re-parses, is idempotent, and agrees with the English formatter |
| edge_let_followed_by_a_literal_stays_an_ordinary_identifier | `let` followed by `5`/text/`yes`/`nothing` stays an expression on the variable `let` and runs on both VMs |
| edge_terse_alias_programs_compile_identically_in_stage2 | Stage-2 terse parity: terse `let`/`ret` programs compile byte-identically in stages 1 and 2; malformed forms are refused cleanly with no `.rbc`; the S2 source walk covers `corpus/`, `examples/`, `modules/` and `bootstrap/` recursively over `.rb`/`.rbl`/`.redblue` |
| edge_terse_alias_guard_reads_the_statement_shape_not_the_bare_word | False-positive boundary of the corpus guard: English statements about variables named `let`/`ret` (`ret at 0`, `let + 1`, `ret - 1`, `let at 0`) are not aliases, while `let x = 5` / `ret x` are |
| edge_deep_nested_if_with_conditions_fits_the_test_thread_stack | Resource/nesting boundary: blocks at `MAX_BLOCK_DEPTH` with expression conditions parse on a 2 MiB test thread; one past is a clean spanned parser error naming the depth limit |
| block_dispatcher_keeps_every_block_form_parseable | Every block starter (`if`, `unless`, `for`, `while`, `repeat`, `to`, `object`, `try`, `test`, `module`, `using`, `when`) still parses through the stack-safe block dispatcher |
| edge_missing_end_for_every_block_starter_is_a_spanned_parser_error | Failure assertion: every block starter (including `for`, `using` and `when`) without its closing `end` returns a spanned `Error::Parser` instead of a panic or silent accept |
| edge_when_chain_is_dispatched_through_the_block_depth_budget | Resource/nesting boundary: a `when` chain at `MAX_BLOCK_DEPTH` parses on a 2 MiB test thread; one past is a clean spanned parser error naming the depth limit |

### Edge-case matrix coverage

| Row | Status | Evidence / why |
|---|---|---|
| empty | covered | Empty and comment-only formatter input, bare `ret`, and missing assignment value are tested in `edge_terse_formatter_preserves_comments_and_empty_input`, `edge_terse_bare_ret_and_unary_operands_round_trip`, `edge_malformed_terse_assignment_forms_are_rejected`. |
| singleton | covered | Single-target `let`/property writes and single-value returns are exercised by every equivalence test. |
| boundary | covered | Delimiter boundaries (`=` vs `==`), adjacency boundaries (`ret(3)` vs `ret (1 + 2)`, `ret[0]` vs `ret [items]`, `ret - 1` vs `ret -1`, and `ret-1` as subtraction in `edge_ret_tight_minus_stays_subtraction`), the word/operator boundary on `at` (`let at 0` vs `let at = 5`, `ret at 0` vs bare `ret at`, and `ret at to 5` as a parser error), and single-name vs multiple-name arity are pinned. |
| out_of_bounds | N/A | This phase adds no indexing, slicing, list-length or numeric range operation; indexing semantics are unchanged and only parsed as the existing expression shape. |
| type_mismatch | N/A | The aliases construct the existing AST statement variants unchanged; analyzer/VM type rules are not modified or bypassed. |
| numeric_boundary | N/A | No numeric representation, arithmetic, comparison or formatting rule changed. Negative unary operands (`-1`) and comparison symbols are exercised behaviorally, but no new numeric boundary exists. |
| unicode | N/A | Lexer token text/literal handling is unchanged; the new parser checks identifiers and delimiters using existing tokens and the formatter writes existing string handling untouched. |
| nesting_recursion | covered | Deep nested `if` with expression conditions at the 64-block budget parses on a 2 MiB test thread and one past is a spanned depth error (`edge_deep_nested_if_with_conditions_fits_the_test_thread_stack`); the 70-arm `else if` chain in `else_if_test` exercises the same recursive block path. Comment/nested-branch formatting is exercised in `dual_style_formatter_round_trips_ast_bytecode_and_is_idempotent`. |
| duplicate_missing_keys | covered | Duplicate LHS targets and missing RHS values are rejected in `edge_malformed_terse_assignment_forms_are_rejected`; record key behavior is untouched. |
| malformed_input | covered | Mixed delimiters, missing/extra values, invalid targets, invalid styles/flags and malformed source are covered by three failure-asserting edge tests. |
| resource_limit | covered | The 64-level block budget is exercised on a 2 MiB test thread for both configuration and refusal (`edge_deep_nested_if_with_conditions_fits_the_test_thread_stack`); the block dispatcher keeps the recursive path out of the large statement frame so the budget is reached without a stack overflow. Lookahead inspects at most three tokens and formatter state is reset per call. |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass (exit 0) |
| cargo clippy --all-targets -- -D warnings | pass (finished, zero warnings) |
| cargo test | 4252 passed, 0 failed |
| cargo test --lib | 911 passed, 0 failed |
| cargo test --test parser_hardening_test | 28 passed, 0 failed |
| cargo test --test else_if_test | 18 passed, 0 failed |
| cargo test --test formatter_test | 77 passed, 0 failed |
| cargo test --test terse_style_test | 34 passed, 0 failed |
| cargo test --test bootstrap_selfhost_test terse | 2 passed, 0 failed (51 filtered out) |
| cargo test --test keyword_reservation_test | 50 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| cargo test --test index_words_test | 37 passed, 0 failed |
| cargo test --test unreviewed_work_ack_test | 32 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-163" | PREFLIGHT CLEAN (manifest, report, diff hygiene, test policy pass; fmt/examples skipped because preflight does not build) |

Merge-resolution round (newer `main`): resolved all six conflicted files by
keeping both intents. `src/parser.rs` keeps main's gradual `annotations` field
and record alongside the terse `terse_alias_lines` record and uses
`expect_english_assignment_to` for the mixed-delimiter diagnostic;
`src/formatter.rs` keeps main's annotation emission and adds the terse style,
falling back to English for an annotated `Set` because `let x = 1` has no
annotation spelling; `docs/PERFORMANCE_HISTORY.md` keeps both Phase 157 and
Phase 163 sections; `tests/unreviewed_work_ack_test.rs` keeps every
acknowledgement entry from HEAD plus the recovery branch's rebuilt phase-174
reason; `tests/doc_blocks_runs.txt` and `tests/doc_blocks_fragments.txt` point
at the merged `docs/GRAMMAR.md` block lines (688/735/740/756/763/772/787 runs,
667/747 fragments), verified by `doc_blocks_test` 30/30. Added
`edge_terse_format_keeps_annotated_assignment_english` for the new fallback
branch; `terse_style_test` passes 31/31. Exact observed counts are in the
table.

Resume round 2: the gate failed `grammar_conformance` in
`tests/keyword_reservation_test.rs` because the terse `let ... =` production
added to `docs/GRAMMAR.md` §4.2 had no conformance entry and §4.2's expected
production count was still 1. Fixed by adding a `terse_assignment` `Spec`
(accepted samples exercising `let`, `=`, `,`, `.`, `this` and refused
mixed-delimiter/arity samples) and updating `("4.2", 1)` to `("4.2", 2)`.

Resume round 5 (merge resolution on newer `main`): resolved the conflict in
`tests/doc_blocks_runs.txt` by re-pointing the RUNS entries to the current
`docs/GRAMMAR.md` block openings (659, 706, 711, 727, 734, 743, 758) and
dropping the stale `721` / `SPEC.md:1903` lines; `doc_blocks_test` passes 30/30.
Replaced the stale `dfe76f0` entry in `tests/unreviewed_work_ack_test.rs` with
the rebuilt phase-174 delivery `ea9d693` actually in HEAD's history, keeping the
reason; `unreviewed_work_ack_test` passes 32/32. The tree also carries the
round-4 return-`expect` parity work (`src/parser.rs`, `src/bytecode/codegen.rs`,
`src/bytecode/vm.rs`, `bootstrap/compiler.rb`, `tests/index_words_test.rs`) and
its three tests, all green in the suites above. Exact observed counts are in the
table.

Resume round 6 (stack overflow in `else_if_test`): the gate failed
`cargo test` with `fatal runtime error: stack overflow, aborting` in
`edge_a_chain_deeper_than_the_block_budget_is_a_spanned_parser_error`.
Reproduced with a direct parse of the same 70-arm chain inside a 2 MiB test
thread; a 63-arm chain also overflowed while the identical-depth nested `if`
from `parser_hardening_test` passed. The recursive block path held
`parse_statement_inner` — a large unoptimised frame carrying every statement
arm's temporaries, measured at about 31 KiB per nesting level — on the stack.
Routed block starters through the new small `parse_block_statement_inner`
dispatcher and shared `wrap_statement` (keeping the `module` closing-span
extension). `cargo test --test else_if_test` now passes 18/18 and
`parser_hardening_test` 28/28.

Review round fix (`when` block budget and one block table): `when ... matches`
is a `... end` block whose arm bodies recurse through `parse_statement`, but it
was missing from `opens_block()` and the dispatcher, so nested `when` chains
recursed through the large `parse_statement_inner` frame with no limit. Both
the depth question and the arm dispatch now come from the single `BlockStarter`
table (`block_starter`), which includes `using` and `when` alongside the ten
`TokenKind` forms, and the now-dead block arms were removed from
`parse_statement_inner`. Added `for each`, `using` and `when` to both
`parser_hardening_test` block lists plus
`edge_when_chain_is_dispatched_through_the_block_depth_budget`. Single observed
suite counts after the fix: `cargo test --lib` 910 passed / 0 failed,
`cargo test --test parser_hardening_test` 28 passed / 0 failed.

## Invariants touched

- Existing English programs and existing `examples/*.rb` / `modules/*.rb` syntax remain valid: terse aliases are additive and context-sensitive at statement position; `let`/`ret` are not added to the reserved keyword table.
- Default `formatter::format` / `rb format` output remains canonical English, with one deliberate fix: English `not` on a numeric literal now writes `not 1` instead of the old `not1` (which did not re-parse as the same program, because `not1` is a single identifier). Every other English spelling is byte-for-byte unchanged, and `edge_english_not_keeps_its_space_before_a_number` pins it.
- Terse formatting is a re-spelling, never a re-parse: a returned expression rooted at the name `at` (`at[0]`, `at(0)`, `at - 1`, chains of them) keeps parentheses so the terse output builds the same `Statement::GiveBack` the English source built. `edge_terse_return_of_at_stays_a_return` pins the output, bytecode and the failure of the unguarded spelling.
- No `Value`, `Error`, pipeline-stage or `.rb` extension invariant was changed. One expression rule was extended: `expect … to be …` is a primary expression that answers `nothing` when the comparison holds and fails the run on mismatch, on both the tree-walking and bytecode VMs and in the stage-2 compiler.
- Published grammar updated in the same phase: `docs/GRAMMAR.md` §4.2/§4.4 describe the terse `let`/`ret` productions and §1.3 states they are positional aliases, not reserved keywords.

## Known gaps / follow-ups

- Stage-2 terse parity (F-163-01) is resolved: `bootstrap/compiler.rb` mirrors
  stage 1's terse `let`/`ret` lookahead (`terse_let_alias_ahead` /
  `terse_ret_alias_ahead`) and `parse_terse_set`/`parse_terse_ret` build the
  same `Set`/`SetMultiple`/`SetProperty`/`GiveBack` nodes, so terse-alias
  sources are no longer excluded from the S2/S3 corpus.
  `bootstrap_selfhost_test::edge_terse_alias_programs_compile_identically_in_stage2`
  pins byte-identical stage-1/stage-2 `.rbc` output for every terse shape and
  clean refusal for malformed forms (no `.rbc` written). Recorded as
  `[RESOLVED by phase-163]` in `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` and
  `phases/phase-163/FINDINGS.md` §1; no follow-up remains.
- Terse boolean word operators remain `and`/`or`; `&&`/`||` remain documented NOT IMPLEMENTED and are still refused by the existing keyword reservation tests.
- The roadmap's `fn`/further alias surface is Phase 185, not this phase.
- `rb format` currently selects styles via `--style=english|terse` (with `compact`/`canonical` accepted as aliases); no persistent config file is added.
