# Phase 195 — Parametric Polymorphism & Optional Generic Type Contracts

## Reproduction (before → after)

Before the change, a generic instantiation in a gradual annotation was refused by
the parser, not checked by the analyzer:

```
$ cat repro.rb
to consume(s : stack of number)
    set t : stack of number to s
    say t
end

before: ParserError: Expected a type after ':' — number, text, yes/no, nothing,
        anything or list of <type> — but got 'stack'
after:  front end accepts the program (parse + analyze)
```

A contradicting instantiation is now an `AnalyzerError` naming both types at the
declaring colon:

```
to consume(s : stack of text)
    set t : stack of number to s
end
AnalyzerError: 't' is declared as stack of number, but the value is stack of text
```

## What changed

| File | Lines | What |
|---|---|---|
| src/parser.rs | +170 −29 | `TypeExpr::Generic(name, arguments)`; `parse_primary_type` reads `name of generic_argument { and generic_argument }` at the top of a type expression and `parse_generic_argument` reads one argument, where a bare nested generic takes exactly one argument (`and` binds to the outermost generic), `list of` reads its element in the same position, and `( type_expression )` groups a wider type back into one operand; `record` and `function` stay excluded from generic names; `parse_generic_arguments`; `describe` writes the instantiation back with parentheses exactly where a bare spelling would read differently, including a nested union inside a union member; `admits` checks name, arity and each argument recursively and keeps generic instantiations nominal (refusing concrete runtime types, while `Anything` remains the gradual unknown); error message lists the generic spelling and a parenthesized type. |
| docs/GRAMMAR.md | +23 −7 | §2.1 moves `generic_type` from Not Implemented to implemented, adds the `generic_argument` production and `'(' type_expression ')'` grouping to `primitive_type`, states the outermost-`and` precedence rule, the excluded generic names, the pairwise/arity checking rule and that a generic instantiation is nominal with no concrete runtime inhabitant. |
| SPEC.md | +10 −3 | "Complex Types" lists `name of <type>` among the implemented annotation vocabulary, states the pairwise/arity rule, states that a generic instantiation is nominal so concrete values such as `[1, 2]` and `1` are analyzer errors while the gradual unknown is accepted, and states that `and` joins the arguments of the outermost instantiation with parentheses grouping a nested one; record/object/function stay Not Implemented. |
| tests/generic_type_annotation_test.rs | +427 −5 | 31 tests: matching instantiations, single/multi/triple-argument, mismatched argument, generic name mismatch, generic-vs-plain, nominal refusal of concrete literal values, arity mismatch (top-level and grouped nested), nested generics, parsed-tree/arity assertions for the outermost-`and` precedence, grouped nested arguments, `list of` in argument position and a generic as a top-level `list of` element, describe → re-parse fixed point including union-of-union nesting, unclosed group, malformed `stack of`, trailing `and`, `list` not a generic name, record/function refusal, unknown bare name, union around a generic, formatter round trip, Unicode generic name, nesting guard, `anything`/`nothing` arguments, constant/field/return hosts each refused, explicit error-result assertion. |
| tests/type_annotation_test.rs | +15 −11 | Removes `box of number and text` from the still-refused list and the `generic_type` Not-Implemented doc anchors; adds `generic_type` to the implemented-production marker check and pins `record of number` / `function of number` refusals. |
| tests/keyword_reservation_test.rs | +40 −8 | Conformance entry `generic_type` moves from `NotImplemented` to `Parses` with accepted/refused samples (including the ungrouped and grouped nested spellings); a `generic_argument` entry covers the new production; §2.1's expected production count 9 → 10. |
| tests/doc_blocks_*.txt | ± | Re-keyed doc block line anchors after the SPEC.md and docs/GRAMMAR.md edits shifted the fenced blocks. |

## Tests added

| Test | Edge class covered |
|---|---|
| a_matching_generic_instantiation_passes | singleton (one argument), success path |
| a_multi_argument_generic_instantiation_passes | boundary (two arguments) |
| a_mismatched_generic_argument_is_rejected | type_mismatch (asserts AnalyzerError, span, both types named) |
| edge_a_generic_name_mismatch_is_rejected | type_mismatch (equal arity and arguments, different generic names) |
| edge_a_generic_is_not_admitted_as_its_element_type | type_mismatch (generic vs plain type) |
| edge_generic_arity_mismatch_is_rejected | arity mismatch (1 vs 2 arguments) |
| edge_nested_generic_mismatch_is_rejected | nesting (inner argument contradicts) |
| edge_nested_generic_instantiation_passes | nesting success |
| edge_and_binds_to_the_outermost_generic | structure/arity (parsed tree of `pair of stack of number and text` is a 2-argument pair of a 1-argument stack and text, not a 1-argument pair of a 2-argument stack) |
| edge_a_nested_generic_keeps_the_siblings_on_both_sides | structure/arity (nested generic in the middle of a 3-argument list keeps both siblings) |
| edge_parentheses_group_a_nested_generic_argument | grouping (`pair of (stack of number and text) and yes/no` is a 2-argument pair of a 2-argument stack and yes/no) |
| edge_a_list_argument_takes_one_element_and_keeps_the_sibling | boundary (`list of` element in argument position keeps the enclosing `and`) |
| edge_a_described_generic_reparses_to_the_same_tree | determinism (describe → re-parse gives the identical tree, including where parentheses are needed) |
| edge_an_unclosed_grouped_type_is_rejected | malformed_input (unclosed `(` refused with position and "Expected ')'") |
| edge_an_ungrouped_nested_generic_is_an_outer_argument | type_mismatch (the ungrouped spelling is the outermost-`and` reading) |
| edge_a_generic_without_an_argument_is_rejected | malformed_input (`stack of` with no argument) |
| edge_a_generic_with_a_trailing_and_is_rejected | malformed_input (`stack of number and` with no final argument) |
| edge_list_is_not_read_as_a_generic_name | malformed_input (`list of number and text` refused) |
| edge_record_and_function_of_are_still_refused_as_types | malformed_input (`record of number`, `function of number` refused) |
| edge_an_unknown_type_name_is_still_refused | malformed_input (unknown bare name) |
| edge_a_generic_in_a_union_stays_an_optional_value | empty/nothing (`or nothing`), type_mismatch |
| a_generic_annotation_round_trips_through_the_formatter | deterministic formatter fixed point |
| edge_a_unicode_generic_name_is_checked | unicode identifier, accept + reject |
| edge_a_deeply_nested_generic_annotation_is_reported_not_overflowed | resource_limit (nesting guard) |
| edge_generic_three_arguments_check_every_position | boundary (three arguments; last position contradiction) |
| edge_generic_nested_arity_mismatch_is_rejected | nesting (grouped inner generic arity 1 vs 2) |
| edge_a_generic_argument_may_be_anything_but_not_nothing | type_mismatch (gradual `anything` vs `nothing` argument) |
| edge_a_generic_contract_is_checked_on_constant_field_and_return | type_mismatch on each host: constant, field default and return each have an explicit refusal asserting AnalyzerError, span and both described types |
| edge_a_generic_argument_mismatch_is_an_error_result | failure assertion (`analyze` returns `Err`) |
| edge_a_concrete_value_does_not_inhabit_a_generic_instantiation | type_mismatch / nominal contract (list, number and text literals refused; gradual unknown accepted) |
| edge_a_generic_list_element_keeps_its_arguments_and_reparses | structure/arity and determinism (generic as a top-level `list of` element parses and describes back to the same tree) |

Edge-case matrix rows not covered, and why:

- **empty / zero** — an instantiation with zero arguments is `stack of`, which
  is the malformed-input test; a generic type has no meaningful empty-value
  form beyond `nothing` in a union, covered by the union test.
- **out_of_bounds** — no indexing or bounds exist in a type expression; the
  arity mismatch test covers the only count boundary there is.
- **numeric_boundary** — generics carry no numeric semantics; they only compare
  argument types, so `0/0`, `NaN`, `2^53±1` are N/A.
- **duplicate_missing_keys** — type expressions have no keys; a missing argument
  is covered by the malformed-input test.
- **resource_limit** — covered by the deep-nesting test (5000 levels).

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 886 passed, 0 failed |
| cargo test --test generic_type_annotation_test | 31 passed, 0 failed |
| cargo test --test type_annotation_test | 18 passed, 0 failed |
| cargo test --test gradual_type_annotation_test | 38 passed, 0 failed |
| cargo test --test keyword_reservation_test | 47 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| cargo test --test formatter_test | 77 passed, 0 failed |
| cargo test --test tooling_grammar_test | 185 passed, 0 failed |
| cargo test --test handout_claims_test | 7 passed, 0 failed |
| cargo test --test diagnostics_test | 29 passed, 0 failed |
| cargo test --test doc_test | 20 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-195" | PREFLIGHT CLEAN — phase-195 (report/diff/test-policy checks pass; fmt/examples skipped, no build) |

## Invariants touched

- None. This is opt-in annotation-only surface: a program that writes no
  `: name of <type>` annotation parses, analyzes and runs exactly as before,
  and no runtime value or VM instruction changed.
- `TypeExpr` gained a `Generic(String, Vec<TypeExpr>)` variant; `TypeExpr` is
  not part of the documented public value surface (`Value` is untouched).
- Documented refusals preserved: `record of`, `object`, `function`, `needs`,
  `gives`, the `as` spelling, unknown bare type names and `set numbers to list
  of number` still refuse as before.
- New annotation-only spellings: `( type_expression )` grouping inside an
  annotation, where `(` after a type was a parser error before; and the
  outermost-`and` precedence rule that grouping disambiguates.

## Known gaps / follow-ups

- A generic instantiation is nominal: no concrete runtime value inhabits it,
  so storing `[1, 2]` or `1` in a `stack of number` is an `AnalyzerError`; only
  another matching instantiation (or the gradual unknown from an unannotated
  expression) is admitted. Runtime representation and monomorphisation remain
  future work.
- Only generic *type expressions* in annotations are implemented, as checked by
  the gradual analyzer. A `type Stack of item ... end` declaration, spelling
  arguments with a `type` declaration, and monomorphised code generation are
  not implemented; the roadmap entry `docs/FUTURE_ROADMAP_AND_DEFERRED.md`
  §18 describes the wider feature. No FINDINGS.md entry added for that since
  the roadmap already tracks it.
- Generic arguments are read in argument position (`generic_argument` in
  `docs/GRAMMAR.md` §2.1), matching `list of`: `stack of number or nothing` is
  an optional stack (union), not a generic over a union. `and` binds to the
  outermost generic, so `pair of stack of number and text` is a pair of a stack
  of number and the text (two arguments, the first a one-argument `stack`), and
  `triple of number and stack of text and yes/no` is a three-argument `triple`.
  A nested instantiation that needs its own `and` list or union is grouped in
  parentheses — `pair of (stack of number and text) and text` — and `describe`
  writes the parentheses exactly where re-parsing would otherwise differ. The
  parsed tree and arity are asserted directly in
  `tests/generic_type_annotation_test.rs`, not only the rendered spelling.
