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

## What changed

| File | Lines | What |
|---|---|---|
| src/parser.rs | +374 −4 | Positional terse statement aliases: `let x = value`, `let a, b = x, y`, `let obj.field = value` and `let this.field = value` build the same `Set`, `SetMultiple` and `SetProperty` nodes as `set ... to`, and `ret [expr]` builds the same `GiveBack` node as `give back [expr]`. `let`/`ret` stay ordinary identifiers outside those statement shapes. Mixed delimiters (`let x to 1`, `let x == 1`, `set x = 1`, `set x == 1`, `set x != 1`, `set x is 1`, `constant x = 1`) are clean `Error::Parser` diagnostics naming the conflicting spelling, and malformed arity/duplicate targets/empty values fail in the parser. The lookahead preserves `ret` as a function/array variable (`ret(3)`, `ret[0]`, `ret at 0`, `ret - 1`) while `ret -1`, `ret -x`, `ret !no`, spaced `ret (expr)`, `ret [items]` and bare `ret` are the terse return. |
| src/formatter.rs | +124 −14 | Added `FormatStyle::{English, Terse}` with `Default = English`, `FormatStyle::parse` accepting `english`/`canonical` and `terse`/`compact`, `Formatter::with_style`/`style`/`set_style`, `format_with_style` and the `format_style`/`Style` aliases. English output is unchanged byte-for-byte. Terse output projects assignments to `let ... =`, returns to `ret`, equality/inequality to `==`/`!=`, and unary negation/not to `-x`/`!x`, preserving comments and idempotence. |
| src/lib.rs | +88 −49 | Replaced the fixed-arity `rb format` arms with `format_args`, accepting `rb format [--style=english\|terse\|compact\|canonical] [--check] <file>` in any flag/file order, rejecting unknown styles/flags and missing values cleanly, and comparing `--check` against the selected style. Help text names the style option. |
| tests/terse_style_test.rs | +698 | 13 new Rust tests covering AST/bytecode/output equivalence, both formatting directions, idempotence, comments, identifier collisions, mixed/malformed input refusals and real CLI invocations. |

## Tests added

| Test | Edge class covered |
|---|---|
| terse_ret_and_let_produce_the_same_output_as_english | Happy path; output and bytecode parity with English |
| terse_operators_match_the_english_comparisons | Symbolic comparisons `>`, `!=` and branching behavior |
| edge_terse_multiple_assignment_and_property_match_english | Multiple targets and property writes; formatter round-trip |
| edge_terse_bare_ret_and_unary_operands_round_trip | Bare return, `!no`, `-1`, `ret (expr)` spacing, round-trip |
| edge_variables_named_let_and_ret_keep_working | `let`/`ret` remain usable variable names; formatter round-trip |
| edge_ret_identifier_forms_are_not_swallowed_by_the_alias | Calls `ret(3)`/`let(4)`, index `ret[0]`/`ret at 0`, subtraction `ret - 1` vs negative `ret -1`, spaced parenthesized return |
| dual_style_formatter_round_trips_ast_bytecode_and_is_idempotent | Both styles, comments, format_style alias, bytecode equivalence, idempotence, English↔terse round-trip |
| edge_terse_formatter_preserves_comments_and_empty_input | Empty input, comment-only input, leading/trailing comments on `let`/`if`/`ret` |
| edge_mixed_assignment_delimiters_are_rejected_cleanly | Failure assertion: mixed `let`/`set`/`constant` delimiters, `==`, `!=`, `to`, `is` refused by parser, runner and formatter |
| edge_malformed_terse_assignment_forms_are_rejected | Failure assertion: missing value, extra values, missing RHS, duplicate target name, invalid target/value token |
| edge_formatter_with_style_reuses_formatter_without_state_leak | `Formatter::with_style`, `style`, `set_style`, reusable formatter state |
| cli_format_style_options_and_checks | Real `rb format` CLI: default, `--style=terse`, `--style=compact`, spaced `--style terse`, English/canonical, `--check` for both styles, flag after path |
| edge_cli_format_rejects_unknown_style_and_malformed_source | Failure assertions: unknown style, unknown flag, missing style value, malformed source in chosen style |

### Edge-case matrix coverage

| Row | Status | Evidence / why |
|---|---|---|
| empty | covered | Empty and comment-only formatter input, bare `ret`, and missing assignment value are tested in `edge_terse_formatter_preserves_comments_and_empty_input`, `edge_terse_bare_ret_and_unary_operands_round_trip`, `edge_malformed_terse_assignment_forms_are_rejected`. |
| singleton | covered | Single-target `let`/property writes and single-value returns are exercised by every equivalence test. |
| boundary | covered | Delimiter boundaries (`=` vs `==`), adjacency boundaries (`ret(3)` vs `ret (1 + 2)`, `ret[0]` vs `ret [items]`, `ret - 1` vs `ret -1`), and single-name vs multiple-name arity are pinned. |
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
| cargo test --lib | 853 passed, 0 failed |
| cargo test --test terse_style_test ... (10 targeted integration suites: terse_style_test, formatter_test, keyword_reservation_test, parser_hardening_test, diagnostics_test, constant_test, type_annotation_test, tooling_grammar_test, index_words_test, return_unwind_test) | pass, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-163" | pass (preflight diff checks only) |

## Invariants touched

- Existing English programs and existing `examples/*.rb` / `modules/*.rb` syntax remain valid: terse aliases are additive and context-sensitive at statement position; `let`/`ret` are not added to the reserved keyword table.
- Default `formatter::format` / `rb format` output remains canonical English byte-for-byte.
- No `Value`, `Error`, pipeline-stage or `.rb` extension invariant was changed.

## Known gaps / follow-ups

- Terse boolean word operators remain `and`/`or`; `&&`/`||` remain documented NOT IMPLEMENTED and are still refused by the existing keyword reservation tests.
- The roadmap's `fn`/further alias surface is Phase 185, not this phase.
- `rb format` currently selects styles via `--style=english|terse` (with `compact`/`canonical` accepted as aliases); no persistent config file is added.
