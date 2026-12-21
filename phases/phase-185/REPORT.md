# Phase 185 — Support Optional Terse Keywords (`let`, `fn`, `ret`) Alongside English Syntax

## Reproduced wrong output

Before the change, `fn` was not read as a declaration:

```
$ printf 'fn add(a, b)\n    ret a + b\nend\nsay add(2, 3)\n' > target/tmp/repro185/fn.rb
$ ./target/debug/rb run target/tmp/repro185/fn.rb
Error: ParserError: Unexpected token 'end'
  --> target/tmp/repro185/fn.rb:3:1
3 | end
  | ^^^
```

`let` and `ret` already landed in phase 163; `fn name(...) ... end` was the
missing terse keyword.

## What changed

| File | Lines | What |
|---|---|---|
| src/parser.rs | +165 −6 | Added contextual `BlockStarter::Fn` recognized by `terse_function_ahead`: `fn name(...) ... end` parses through the shared callable parser into the same `Statement::Function` as `to`. `fn` stays an ordinary identifier for calls/indexes/properties/arithmetic, with the `at` index guard matching `let`/`ret` and tight `fn at(x)` recognized as a declaration named `at`. Malformed literal-name headers (`fn 5`) are taken as declarations so they produce a parser error rather than splitting into two expression statements. Terse `fn` lines are recorded in `terse_alias_lines`. `open_block_depth` recognizes the contextual `fn` opener through `terse_fn_ahead_at`, so the REPL continues a terse declaration. |
| src/formatter.rs | +6 −1 | Terse formatting emits `fn ` for uncached function declarations; English/canonical formatting continues to emit `to `, so compact aliases normalize to plain English. Cached functions keep the existing `lru_cache(...) to` spelling. |
| bootstrap/compiler.rb | +87 −0 | Stage-2 compiler parity: `terse_fn_alias_ahead` and the `parse_statement`/`is_expression_statement` arms dispatch `fn` to the same `parse_function` callable path as `to`, with the same `at` and malformed-header lookahead as stage 1. |
| docs/GRAMMAR.md | +13 −4 | §1.3 now notes `fn` is positional and not reserved. §4.5 documents `terse_function_decl = 'fn' identifier ... 'end'`. |
| tests/terse_function_test.rs | +459 −0 | 10 new tests covering byte-identical AST/bytecode/output parity, recursion/nesting/unicode/annotations, formatter projection and idempotence, ordinary-identifier usage, tight `fn at(x)` vs spaced `fn at (x)`/`fn at 0` boundaries, malformed header failures, and verbose/terse diagnostic parity. |
| tests/bootstrap_selfhost_test.rs | +47 −2 | Added accepted and malformed `fn` programs to the existing stage-1/stage-2 byte-identity test, and extended the terse-alias guard test to assert `fn` declarations record their line while identifier-shaped uses record none. |
| tests/keyword_reservation_test.rs | +12 −1 | Added the `terse_function_decl` grammar conformance entry and updated §4.5's expected production count from 2 to 3. |
| tests/doc_blocks_runs.txt, tests/doc_blocks_fragments.txt | +8 −8 | Re-anchored `docs/GRAMMAR.md` code-block line references after the §1.3/§4.5 documentation additions shifted them by 9 lines. |

## Tests added

| Test | Edge class covered |
|---|---|
| terse_fn_matches_english_function_bytecode_and_output | Happy path; byte-identical bytecode and identical runtime output vs `to` |
| edge_fn_nested_recursion_unicode_and_annotations_match_english | Nesting/recursion, zero parameters, annotations and Unicode names |
| edge_fn_formatter_projects_between_terse_and_canonical_english | Formatter round-trip, idempotence, English/canonical normalization, bytecode parity |
| edge_fn_remains_an_ordinary_identifier | Backwards compatibility: variable/function named `fn`, calls, indexes, `fn at 0`/`fn[1]`, property and arithmetic forms |
| edge_fn_malformed_headers_fail_cleanly_with_parser_errors | Failure assertions: unclosed params, bad parameter, missing `end`, literal name; parser/formatter/compiler refuse cleanly |
| edge_fn_malformed_headers_match_verbose_to_diagnostics | Backwards-compatible error messaging: every corresponding `fn` malformed header gives the same diagnostic as `to` |
| edge_terse_keywords_mix_with_english_and_empty_bodies | Mixed terse/English declarations, empty function bodies, bytecode and output parity |
| edge_terse_malformed_let_fn_ret_headers_report_parser_errors | Failure assertions for malformed `let`, `fn` and `ret` headers |
| edge_terse_keywords_are_ordinary_identifiers_together | Variables named `let`, `ret` and `fn` coexist with the aliases |
| edge_fn_at_tight_parameter_list_is_a_declaration_but_spaced_at_is_an_index | Boundary: tight `fn at(x)` declaration runs; `fn at (x)` and `fn at 0` remain index expressions |
| open_block_depth_counts_every_block_form (extended) | REPL continuation: terse `fn` declaration counts as one open block; `fn(3)`, `fn at 0`, `fn at (x)` and `set fn to 1` count zero |
| edge_terse_alias_guard_reads_the_statement_shape_not_the_bare_word (extended) | Terse alias guard records `fn` declaration lines and ignores ordinary identifier-shaped uses |

### Edge-case matrix coverage

| Row | Status | Evidence / why |
|---|---|---|
| empty | covered | Zero-parameter `fn zero()` and empty/nested declarations in `edge_fn_nested_recursion_unicode_and_annotations_match_english`; malformed empty literal name `fn 5()` fails. |
| singleton | covered | Single-parameter `fn typed(x : number)` and zero-argument calls are compared to English. |
| boundary | covered | Tight `fn at(x)` declaration runs in `edge_fn_at_tight_parameter_list_is_a_declaration_but_spaced_at_is_an_index`, while `fn at (x)`, `fn at 0` and `fn[1]`/`fn.x`/`fn + 1` remain expression boundaries; identifier named `fn` remains valid. |
| out_of_bounds | N/A | No indexing, slicing or numeric range behavior changed; existing index expressions are only parsed through the same expression path. |
| type_mismatch | N/A | The alias builds the existing `Statement::Function` node; analyzer/runtime type rules are untouched. |
| numeric_boundary | N/A | No numeric representation, arithmetic or comparison rule changed. |
| unicode | covered | `fn 名前(x)` is parsed, formatted and run identically to `to 名前(x)`. |
| nesting_recursion | covered | Recursive `fn factorial` and a nested `fn inner` inside `fn outer` are checked for bytecode/output parity. |
| duplicate_missing_keys | N/A | No record keys or record operations changed. |
| malformed_input | covered | `fn add(a,`, `fn add(a, 1)`, missing `end` and `fn 5()` all fail as spanned `Error::Parser` diagnostics, with the same messages as `to`. |
| resource_limit | covered | `fn` is a new block opener (`BlockStarter::Fn`) and a new recursion path, so `edge_deeply_nested_blocks_are_a_clean_error_not_a_stack_overflow` now includes `fn deep()` in its opener table and `edge_deeply_nested_functions_are_a_clean_error_not_a_stack_overflow` exercises both `to f()` and `fn f()` past `MAX_BLOCK_DEPTH`, each asserting a clean spanned parser error. |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 928 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| cargo test --test terse_function_test | 10 passed, 0 failed |
| cargo test --test terse_style_test | 34 passed, 0 failed |
| cargo test --test keyword_reservation_test | 50 passed, 0 failed |
| cargo test --test bootstrap_selfhost_test edge_terse_alias_programs_compile_identically_in_stage2 | 1 passed, 0 failed (52 filtered out) |
| cargo test --test bootstrap_selfhost_test edge_terse_alias_guard_reads_the_statement_shape_not_the_bare_word | 1 passed, 0 failed (52 filtered out) |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-185" | PREFLIGHT CLEAN |

## Invariants touched

- `fn` is a contextual statement alias, not a reserved keyword and not added to `KEYWORDS`; programs using `fn` as a variable/function name continue to work.
- `fn name(...) ... end` builds the exact same `Statement::Function` AST node and bytecode as `to name(...) ... end`.
- English `to` syntax and existing `let`/`ret`/formatter behavior are unchanged; malformed `fn` headers reuse the existing callable diagnostics.

## Known gaps / follow-ups

- Methods (`to can ...` inside an object) and cached functions (`lru_cache(...) to`) keep their existing English spellings in terse format; the phase only aliases function declarations.
