# Phase 163 — Support Terse Block/Control Aliases & Canonical Dual-Style Formatter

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

## What changed

| File | Lines | What |
|---|---|---|
| src/parser.rs | +397 −4 | Positional terse statement aliases: `let x = value`, `let a, b = x, y`, `let obj.field = value` and `let this.field = value` build the same `Set`, `SetMultiple` and `SetProperty` nodes as `set ... to`, and `ret [expr]` builds the same `GiveBack` node as `give back [expr]`. `let`/`ret` stay ordinary identifiers outside those statement shapes. Mixed delimiters (`let x to 1`, `let x == 1`, `set x = 1`, `set x == 1`, `set x != 1`, `set x is 1`, `constant x = 1`) are clean `Error::Parser` diagnostics naming the conflicting spelling, and malformed arity/duplicate targets/empty values fail in the parser. The lookahead preserves `ret` as a function/array variable (`ret(3)`, `ret[0]`, `ret at 0`, `ret - 1`) while `ret -1`, `ret -x`, `ret !no`, spaced `ret (expr)`, `ret [items]` and bare `ret` are the terse return. The same `at` guard applies to `let`: `let at 0` and `let at at` are index expressions on the variable `let`, while `let at = 5` assigns to the variable `at`. Both `at` guards exclude `TokenKind::To` so `let at to 1` keeps its mixed-delimiter diagnostic and `ret at to 5` is not read as an index on `ret`. |
| docs/GRAMMAR.md | +19 −0 | Spec updated for the new surface: §4.2 adds the terse `let … =` assignment productions, §4.4 adds `'ret' [ expression ]`, and §1.3 notes that `let`/`ret` are positional aliases, not reserved keywords. |
| src/formatter.rs | +171 −14 | Added `FormatStyle::{English, Terse}` with `Default = English`, `FormatStyle::parse` accepting `english`/`canonical` and `terse`/`compact`, `Formatter::with_style`/`style`/`set_style`, `format_with_style` and the `format_style`/`Style` aliases. Terse output projects assignments to `let ... =`, returns to `ret`, equality/inequality to `==`/`!=`, and unary negation/not to `-x`/`!x`, preserving comments and idempotence. One English output fix is intentional and is **not** byte-identical to the old formatter: English `not` on a numeric literal now writes `not 1` instead of the old `not1` (`not1` lexes as a single identifier, so the old output did not re-parse to the same program). Every other English spelling is unchanged. Terse returns whose expression begins with the name `at` keep parentheses (`ret (at[0])`, `ret (at(0))`, `ret (at - 1)`): the parser reads a bare `ret at <operand>` as an index on the variable `ret`, so without the guard the terse output silently changed the AST of a valid English program. |
| src/lib.rs | +88 −49 | Replaced the fixed-arity `rb format` arms with `format_args`, accepting `rb format [--style=english\|terse\|compact\|canonical] [--check] <file>` in any flag/file order, rejecting unknown styles/flags and missing values cleanly, and comparing `--check` against the selected style. Help text names the style option. |
| tests/terse_style_test.rs | +941, then +112 in resume round | 22 new Rust tests covering AST/bytecode/output equivalence, both formatting directions, idempotence, comments, identifier collisions, `let at …` index forms, `at`-rooted terse returns, `not <number>` spacing, mixed/malformed input refusals, grammar-production pinning and real CLI invocations. |
| tests/doc_blocks_runs.txt | 7 lines changed | Re-pointed the seven `docs/GRAMMAR.md` RUNS entries to their current block opening lines after the grammar documentation grew by 19 lines. |
| tests/doc_blocks_fragments.txt | 2 lines changed | Re-pointed the two `docs/GRAMMAR.md` FRAGMENT entries to their current block opening lines after the same documentation growth. |
| tests/keyword_reservation_test.rs | +119 −1 | Added the `terse_assignment` conformance `Spec` for the §4.2 terse production (four accepted forms, two refused mixed delimiters), raised §4.2's expected production count from 1 to 2, and added three tests pinning the documented forms, the mixed-delimiter refusal, the doctored-grammar diagnostic and the orphan-entry diagnostic. |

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
| nesting_recursion | covered / N/A for depth | New paths are constant-token lookahead and existing statement nodes; nested block depth/limits are unchanged. Comment/nested-branch formatting is exercised in `dual_style_formatter_round_trips_ast_bytecode_and_is_idempotent`. |
| duplicate_missing_keys | covered | Duplicate LHS targets and missing RHS values are rejected in `edge_malformed_terse_assignment_forms_are_rejected`; record key behavior is untouched. |
| malformed_input | covered | Mixed delimiters, missing/extra values, invalid targets, invalid styles/flags and malformed source are covered by three failure-asserting edge tests. |
| resource_limit | N/A | Lookahead inspects at most three tokens and formatter state is reset per call; existing parser/VM resource limits are unchanged. |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test (full fast suite) | 1986 passed, 0 failed |
| cargo test --lib | green |
| cargo test --test keyword_reservation_test | green |
| cargo test --test terse_style_test | green |
| cargo test --test formatter_test | green |
| cargo test --test doc_blocks_test | green |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-163" | run below |

Resume round 2: the gate failed `grammar_conformance` in
`tests/keyword_reservation_test.rs` because the terse `let ... =` production
added to `docs/GRAMMAR.md` §4.2 had no conformance entry and §4.2's expected
production count was still 1. Fixed by adding a `terse_assignment` `Spec`
(four accepted samples exercising `let`, `=`, `,`, `.` and `this`, plus two
refused mixed-delimiter samples) and updating `("4.2", 1)` to `("4.2", 2)`.
Added three tests: `edge_terse_assignment_production_matches_its_conformance_entry`
(document shapes, mixed-delimiter refusal, doctored-grammar diagnostic),
`edge_terse_assignment_removed_from_the_document_is_reported` (orphan entry
diagnostic) and `edge_terse_assignment_refusals_hold_through_the_analyzer`
(accepted forms survive the analyzer; malformed/mixed forms are refused).
Before the fix the five `grammar_conformance` tests failed; after it the whole
`keyword_reservation_test` suite is green (all 50 tests in that file green).
The earlier resume round fixed `doc_blocks_test` and the one before added
`terse_style_test`. The gate's pre-fix fast-suite run totalled 1983 tests plus
these 3 new ones, giving the 1986 total above.

## Invariants touched

- Existing English programs and existing `examples/*.rb` / `modules/*.rb` syntax remain valid: terse aliases are additive and context-sensitive at statement position; `let`/`ret` are not added to the reserved keyword table.
- Default `formatter::format` / `rb format` output remains canonical English, with one deliberate fix: English `not` on a numeric literal now writes `not 1` instead of the old `not1` (which did not re-parse as the same program, because `not1` is a single identifier). Every other English spelling is byte-for-byte unchanged, and `edge_english_not_keeps_its_space_before_a_number` pins it.
- Terse formatting is a re-spelling, never a re-parse: a returned expression rooted at the name `at` (`at[0]`, `at(0)`, `at - 1`, chains of them) keeps parentheses so the terse output builds the same `Statement::GiveBack` the English source built. `edge_terse_return_of_at_stays_a_return` pins the output, bytecode and the failure of the unguarded spelling.
- No `Value`, `Error`, pipeline-stage or `.rb` extension invariant was changed.
- Published grammar updated in the same phase: `docs/GRAMMAR.md` §4.2/§4.4 describe the terse `let`/`ret` productions and §1.3 states they are positional aliases, not reserved keywords.

## Known gaps / follow-ups

- Stage-2 compiler divergence: `bootstrap/compiler.rb:690-691` has no `let`/`ret` keyword entry and `bootstrap/compiler.rb:892-905` has no statement arm for either, so the terse surface this phase adds to the Rust parser (`src/parser.rs:657-662`) is not parsed by the Redblue-written compiler. Mirroring the lookahead also needs token columns the bootstrap lexer does not record (`bootstrap/compiler.rb:585`, `:654`, `:680`). Recorded as `[BLOCKED_BY_CORE]` F-163-01 in `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` and `phases/phase-163/FINDINGS.md` for a follow-up phase (Phase 173).
- Terse boolean word operators remain `and`/`or`; `&&`/`||` remain documented NOT IMPLEMENTED and are still refused by the existing keyword reservation tests.
- The roadmap's `fn`/further alias surface is Phase 185, not this phase.
- `rb format` currently selects styles via `--style=english|terse` (with `compact`/`canonical` accepted as aliases); no persistent config file is added.
