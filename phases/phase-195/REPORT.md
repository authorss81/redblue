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
| src/parser.rs | +42 −8 | `TypeExpr::Generic(name, arguments)`; `parse_primary_type` reads `name of primary [ { and primary } ]`; `parse_generic_arguments`; `describe` writes the instantiation back; `admits` checks name, arity and each argument recursively; error message lists the generic spelling. |
| docs/GRAMMAR.md | ± | §2.1 moves `generic_type` from Not Implemented to implemented, adds it to `primitive_type`, and states the pairwise/arity checking rule. |
| SPEC.md | ± | "Complex Types" lists `name of <type>` among the implemented annotation vocabulary and states the pairwise/arity rule; record/object/function stay Not Implemented. |
| tests/generic_type_annotation_test.rs | +330 (new) | 13 tests: matching instantiations, single/multi-argument, mismatched argument, generic-vs-plain, arity mismatch, nested generics, malformed `stack of`, unknown bare name, union around a generic, formatter round trip, Unicode generic name, nesting guard. |
| tests/type_annotation_test.rs | ± | Removes `box of number and text` from the still-refused list and the `generic_type` Not-Implemented doc anchors; adds `generic_type` to the implemented-production marker check. |
| tests/keyword_reservation_test.rs | ± | Conformance entry `generic_type` moves from `NotImplemented` to `Parses` with accepted/refused samples; the Not-Implemented sample count 17 → 16. |

## Tests added

| Test | Edge class covered |
|---|---|
| a_matching_generic_instantiation_passes | singleton (one argument), success path |
| a_multi_argument_generic_instantiation_passes | boundary (two arguments) |
| a_mismatched_generic_argument_is_rejected | type_mismatch (asserts AnalyzerError, span, both types named) |
| edge_a_generic_is_not_admitted_as_its_element_type | type_mismatch (generic vs plain type) |
| edge_generic_arity_mismatch_is_rejected | arity mismatch (1 vs 2 arguments) |
| edge_nested_generic_mismatch_is_rejected | nesting (inner argument contradicts) |
| edge_nested_generic_instantiation_passes | nesting success |
| edge_a_generic_without_an_argument_is_rejected | malformed_input (`stack of` with no argument) |
| edge_an_unknown_type_name_is_still_refused | malformed_input (unknown bare name) |
| edge_a_generic_in_a_union_stays_an_optional_value | empty/nothing (`or nothing`), type_mismatch |
| a_generic_annotation_round_trips_through_the_formatter | deterministic formatter fixed point |
| edge_a_unicode_generic_name_is_checked | unicode identifier, accept + reject |
| edge_a_deeply_nested_generic_annotation_is_reported_not_overflowed | resource_limit (nesting guard) |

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
| cargo test --test generic_type_annotation_test | 13 passed, 0 failed |
| cargo test --test type_annotation_test | 18 passed, 0 failed |
| cargo test --test gradual_type_annotation_test | 38 passed, 0 failed |
| cargo test --test keyword_reservation_test | 47 passed, 0 failed |
| cargo test --test formatter_test | 77 passed, 0 failed |
| cargo test --test tooling_grammar_test --test handout_claims_test --test diagnostics_test --test doc_test | 29 + 20 + 11 + 7 passed, 0 failed |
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

## Known gaps / follow-ups

- Only generic *type expressions* in annotations are implemented, as checked by
  the gradual analyzer. A `type Stack of item ... end` declaration, spelling
  arguments with a `type` declaration, and monomorphised code generation are
  not implemented; the roadmap entry `docs/FUTURE_ROADMAP_AND_DEFERRED.md`
  §18 describes the wider feature. No FINDINGS.md entry added for that since
  the roadmap already tracks it.
- Generic `name of …` arguments are primary types, matching `list of`, so
  `stack of number or nothing` is an optional stack (union), not a generic over
  a union. Written in `docs/GRAMMAR.md` §2.1 and pinned by a test.
