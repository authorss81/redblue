# Phase 115 — Every GRAMMAR production is checked, not just the keyword table

## What changed
| File | Lines | What |
|---|---|---|
| tests/keyword_reservation_test.rs | +1700 −2 | Extends the existing GRAMMAR guard with a `grammar_conformance` module: it reads every EBNF production out of every fenced block in `docs/GRAMMAR.md`, requires one conformance entry per production, runs an accepted sample through the parser or a refused sample through the whole front end, requires a Not Implemented note for every entry marked as such, and requires every quoted word anywhere in a production plus every top-level literal to be exercised by a sample. A token inside a parsed production cannot be pinned by a refusal alone, and a production-looking line the reader does not recognize is counted and reported rather than dropped. Fourteen tests, including nine checked-in negative cases and a direct refusal test. Round 2 adds the negative cases for a restored `record` prefix, a stale marker that merely uses the words "both forms", and an unrecognized production spelling; the literal check now pins the `record_literal` drift that motivated the phase. Round 3 adds the inverse stale-sample case (a refused sample the front end accepts), a duplicate-entry case, a documented-literal-without-a-sample case, an exact-`in both forms` stale-marker case, and a partial-note case that proves the annotated-form exemption is limited to the annotated literals. Round 4 replaces the phrase-based partial-note matcher with a structured `(partial)` marker plus structural annotated/backticked-literal checks, requires a Not Implemented note that names every refused standalone alternative, and adds the missing-note and different-wording negative cases. The §1.3 keyword tests above it are kept unchanged. |
| docs/GRAMMAR.md | +15 −6 | Corrected `record_literal` to the braces the parser reads (there is no leading `record` word) and recorded that the braces and fields must share one line; marked §4.2 `assignment`, §5.9 `conditional` and §5.10 `assignment_expr` Not Implemented; corrected §4.6's stale claim that `has x default 1` does not parse (it does; only `has x : number` is refused); changed the §4.5 `parameter` note from "in both forms" to the precise "in the annotated forms", and marked every partial note with a structured `(partial)` marker; added partial notes for the refused `isnt`, `&&` and `||` spellings so no documented alternative is backed only by a refused sample. |
| tests/doc_blocks_runs.txt | +7 −7 | Moved the seven `docs/GRAMMAR.md` RUNS keys by +9 for the inserted notes and the record-literal restriction. |
| tests/doc_blocks_fragments.txt | +2 −2 | Moved the two `docs/GRAMMAR.md` fragment keys by +9. |

The keyword-table check in `tests/keyword_reservation_test.rs` is untouched and still runs; this file adds the production-level guard beside it.

## Reproduction
Before the change, the only production read out of `docs/GRAMMAR.md` was the §1.3 keyword table. `docs/GRAMMAR.md` claimed `record_literal = 'record' '{' …`, `assignment = identifier 'to' expression`, and both ternary forms, while the built front end refused all of them:

```
$ printf 'set r to record { x: 1 }\nsay r.x\n' > t.rb && rb run t.rb
Error: AnalyzerError: Unknown variable 'record'

$ printf 'set x to 1\nx to 2\n' > t.rb && rb run t.rb
Error: ParserError: Expected function name

$ printf 'say 1 ? 2 : 3\n' > t.rb && rb run t.rb
Error: LexerError: Unexpected character '?'
```

The new test fails on any production that has neither an accepted sample nor a Not Implemented note, and on any Not Implemented production the front end accepts.

## Tests added
| Test | Edge class covered |
|---|---|
| every_grammar_production_has_a_sample_or_a_not_implemented_marker | empty/coverage: no production may be neither exercised nor marked; also checks every conformance entry still names a production |
| edge_every_not_implemented_production_is_refused | failure assertion: every Not Implemented production carries its note and its samples are refused (`is_err`) |
| edge_a_new_production_without_a_sample_or_marker_is_reported | malformed/new input: a production inserted into the document with no entry is reported |
| edge_a_not_implemented_marker_on_a_production_that_parses_is_reported | stale marker: a blanket Not Implemented note on a production that parses is reported |
| edge_a_blanket_not_implemented_marker_with_a_refused_alternative_is_reported | stale marker: a blanket marker on a production that parses is reported even when a refused alternative still keeps the entry alive |
| edge_a_stale_marker_that_merely_says_both_forms_is_reported | stale marker: a marker that uses the words "both forms" without naming the refused form is still reported |
| edge_a_marker_that_says_in_both_forms_with_both_samples_is_reported | stale marker: the exact spelling "in both forms" is not treated as a partial note when the entry pins both an accepted and a refused sample |
| edge_a_record_prefix_restored_to_the_document_is_reported | documentation drift: restoring the removed `record` prefix is reported because only a refused sample exercises it |
| edge_a_production_the_parser_does_not_recognize_is_reported | coverage: a production written in a spelling the reader drops is caught by the candidate-line count |
| edge_a_not_implemented_entry_whose_production_parses_is_reported | stale entry: a `Kind::NotImplemented` conformance entry whose production parses is reported |
| every_required_grammar_section_has_a_conformance_entry | coverage: sections 2, 4.1, 4.3 and 5 each keep productions matched by exactly one entry |
| edge_every_conformance_sample_matches_its_claim | failure assertion: every accepted sample parses and every refused sample is refused (`is_err`) |
| edge_an_accepted_sample_the_parser_refuses_is_reported | malformed input: an accepted sample the parser refuses is reported |
| edge_an_entry_naming_no_production_is_reported | missing key: an entry that names no production is reported |
| edge_a_not_implemented_entry_without_a_refused_sample_is_reported | missing input: a Not Implemented entry with no refused sample is reported |
| edge_a_refused_sample_the_front_end_accepts_is_reported | failure assertion/stale sample: a sample the table calls refused but the front end accepts is reported, and a malformed addition is confirmed refused (`is_err`) |
| edge_a_production_matched_by_two_entries_is_reported | duplicate key: a production matched by two conformance entries is reported |
| edge_a_literal_documented_without_a_sample_is_reported | malformed input/coverage: a literal added to a production with no sample that exercises it is reported |
| edge_a_bogus_token_in_a_partial_note_production_is_reported | malformed input/partial note: a non-annotated token on a production whose note only refuses the annotated form is reported even when a refused sample contains it |
| edge_a_refused_standalone_alternative_without_a_note_is_reported | missing note: a refused standalone alternative is reported when no Not Implemented note names it |
| edge_a_partial_note_that_uses_different_wording_is_not_a_blanket_marker | structured marker: a partial note's prose does not decide whether it is a blanket marker |

## Gate evidence
- `every_grammar_production_has_a_sample_or_a_not_implemented_marker` found 89 productions and 0 problems.
- `edge_every_not_implemented_production_is_refused` checked 23 Not Implemented samples; all were refused.
- The negative tests insert a production, a stale marker, and a stale `NotImplemented` entry into the real document/table and all are reported. A stale `NotImplemented` entry is now rejected for its accepted samples as well as its refused ones, and a blanket marker is rejected even when the entry also has a refused alternative.
- The resumed tests check sections 2, 4.1, 4.3 and 5 (all productions matched by exactly one entry), run every accepted sample through the parser and every refused sample through the whole front end, and add six more negative cases: an accepted sample the parser refuses, an entry naming no production, a Not Implemented entry with no refused sample, a restored `record` prefix, a stale marker that merely says "both forms", and an unrecognized production spelling.
- The production scan counts every fenced line that looks like `name = rhs`, including uppercase, hyphenated and alternate-operator spellings, and asserts the parsed production count equals that candidate count. The literal scan covers every quoted word anywhere in a production, so reverting `record_literal` to the old `'record' '{' …` spelling fails the guard instead of passing on the `say {a: 1}` sample alone.
- Round 3 pins the three remaining failure branches in `problems`: a refused sample the front end accepts, a production matched by two entries, and a documented literal no sample exercises. Each is a checked-in negative case against the real document/table.
- The partial-note exemption for "only a refused sample exercises it" is limited to literals that sit inside an annotated alternative (a group or alternative that mentions `type_expression`). A bogus non-annotated token on a production such as `property_decl` is still reported even when the doctored refused sample contains it; `edge_a_bogus_token_in_a_partial_note_production_is_reported` doctors `default` to `defaults` to pin that branch.
- A partial note is identified by a structured `(partial)` marker, not by a phrase. The exemption for a refused-only literal is structural: it must sit inside an annotated alternative that mentions `type_expression`, or the partial note must name it in backticks. A blanket marker that merely says "both forms" therefore stays a blanket marker, and a partial note can describe the refused form in fresh words without tripping the guard.
- Every documented standalone alternative the front end refuses must now be named by a Not Implemented note, not merely pinned by a refused sample. `docs/GRAMMAR.md` §1.5 carries such notes for `isnt`, `&&` and `||`; removing one makes `edge_a_refused_standalone_alternative_without_a_note_is_reported` fail.
- Accepted samples are checked by the lexer and parser (syntax only); refused samples are checked through the whole front end (lexer, parser and analyzer). The split is deliberate: `last_value`'s `say $_` is read by the parser but refused by the analyzer outside a session, so it pins the spelling it is meant to pin without claiming the analyzer accepts it.

## Test requirement matrix
| Row | Status |
|---|---|
| empty | Covered: empty list and empty text samples (`say []`, `say "hi"`), plus the production count is checked against every production-looking line in the document rather than only a floor. |
| singleton | Covered: single-element list, one-key record, one-name multiple assignment. |
| boundary | Covered: index `0` and `at 0` in the postfix samples; list/record boundaries. |
| out_of_bounds | N/A: this phase reads grammar text and parses samples; it does not index runtime values. |
| type_mismatch | N/A: no runtime value is produced or compared. |
| numeric_boundary | N/A: numbers appear only as sample literals; no arithmetic edge is under test. |
| unicode | N/A: the guard does not add a Unicode source path; existing lexer tests own it. |
| nesting_recursion | N/A: the guard walks one document once; no recursive language form is under test. |
| duplicate_missing_keys | Covered: duplicate production names (`declaration`, `for_statement`, `method_decl`) are disambiguated by `rhs_contains`; a production matched by two entries and a missing entry are both failures. |
| malformed_input | Covered: the negative cases add a production with no entry, a production in an unrecognized spelling, a restored `record` prefix, a blanket marker on a production that parses (with and without a refused alternative, and one that merely says "both forms"), a `NotImplemented` entry whose accepted samples parse, an accepted sample the parser refuses, a refused sample the front end accepts, and a documented literal no sample exercises. |
| resource_limit | N/A: no unbounded loop, I/O or allocation is introduced; the document is read once. |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --all-targets | 3369 passed, 0 failed |
| cargo test | 3371 passed, 0 failed |
| rbops/verify.sh | pass |

`cargo test --all-targets -- --list` counts 3369 target tests, and a full `cargo test` run passes those 3369 plus 2 doc tests (3371 total); both rows are observed, not inferred.

`rbops/verify.sh phase-115` was run with `RBOPS_ROOT` set to this project checkout so it reads the report written here; the dispatcher harvests `phases/phase-115/REPORT.md` into the pipeline root before the canonical gate.

## Sections covered by the guard
All EBNF sections that contain productions are covered: §1.1–§1.5, §2.1, §3.1–§3.2, §4.1–§4.9, §5.1–§5.11, §6 and §7. The audit therefore names no uncovered section.

## Invariants touched
- None to the language surface. `docs/GRAMMAR.md` now tells the truth about forms the parser already refused, including the record literal's one-line restriction that the parser enforces; no `.rb`, `Value`, `Error`, keyword, `to … end`, `set x to …` or `say` behaviour changed.

## Known gaps / follow-ups
- `SPEC.md` still shows `set person to record { … }`; the parser reads `{ … }`. Recorded in `FINDINGS.md`.
- Record literals still parse only when the braces and fields share one line. `docs/GRAMMAR.md` now states that restriction and the conformance table pins the multiline refusal with a refused sample; the parser limitation remains and is queued as F-115-03 in the ledger. Recorded in `FINDINGS.md` §3.
- `docs/GRAMMAR.md` §1.5 still lists `isnt`, `&&` and `||` as operator spellings, and the front end still refuses all three. Each now carries a structured partial Not Implemented note and a refused sample. `isnt` is F-115-02 and `&&`/`||` are F-115-04 in the ledger. Recorded in `FINDINGS.md` §§2 and 4.
- The guard checks each production with accepted samples and also checks every quoted word anywhere in the production plus every top-level literal alternative (for example `neq_op`'s `is not`, `isnt` and `!=`). A whole alternative the front end still refuses, such as `isnt`, `&&` or `||`, is pinned by a refused sample and named by a partial Not Implemented note; a token inside a parsed production, such as a restored `record` prefix, must be read by an accepted sample. When a refused alternative starts parsing, its sample stops being refused and the guard fails until the table is updated.
