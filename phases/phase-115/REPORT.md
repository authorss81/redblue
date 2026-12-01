# Phase 115 — Every GRAMMAR production is checked, not just the keyword table

## What changed
| File | Lines | What |
|---|---|---|
| tests/keyword_reservation_test.rs | +2857 −0 | Extends the existing GRAMMAR guard with a `grammar_conformance` module: it reads every EBNF production out of every fenced block in `docs/GRAMMAR.md`, requires one conformance entry per production, runs an accepted sample through the parser or a refused sample through the whole front end, requires a Not Implemented note for every entry marked as such, and requires every quoted word anywhere in a production plus every top-level literal to be exercised by a sample. A token inside a parsed production cannot be pinned by a refusal alone, and a production-looking line the reader does not recognize is counted and reported rather than dropped. Fourteen tests, including nine checked-in negative cases and a direct refusal test. Round 2 adds the negative cases for a restored `record` prefix, a stale marker that merely uses the words "both forms", and an unrecognized production spelling; the literal check now pins the `record_literal` drift that motivated the phase. Round 3 adds the inverse stale-sample case (a refused sample the front end accepts), a duplicate-entry case, a documented-literal-without-a-sample case, an exact-`in both forms` stale-marker case, and a partial-note case that proves the annotated-form exemption is limited to the annotated literals. Round 4 replaces the phrase-based partial-note matcher with a structured `(partial)` marker plus structural annotated/backticked-literal checks, requires a Not Implemented note that names every refused standalone alternative, and adds the missing-note and different-wording negative cases. The §1.3 keyword tests above it are kept unchanged. Round 5 adds an exhaustive section guard: a required-section list now covers every section that writes a production (§1.1–§5.11, §6 and §7), so deleting a whole section together with its conformance entry is reported. Before this, only sections 2, 4.1, 4.3 and 5 were protected from becoming empty. The review round adds the reverse direction: a lexer-derived operator-spelling set plus every `Lexer::keywords()` spelling must appear in a production, a nonterminal reference that names no production and no known-external placeholder is reported, and trailing `//` operator spellings are read rather than stripped so a comment cannot hide an undocumented equivalent. The second review round pins each section's production count independently of `SPECS`, so a production deleted together with its conformance entry is reported even when the section stays non-empty. The latest review round makes the §5.3–§5.8 expression productions compose the §1.5 operator productions instead of restating a subset, adds `operator_composition_problems` so every expression operator production must be referenced by the expression production that consumes it and every accepted spelling must be accepted by that production's samples, and pins both directions with two negative cases. The round-2 review fix makes `in_op` a multi-token `'is in'` sequence and adds a refused `say 1 in [1]` sample to both `in_op` and `comparison`, so the two-word form cannot satisfy the bare-`in` spelling and the drift is pinned by a negative sample. The round-3 review fix makes the composition guard compare exact operator spellings (longest-first, so `is not` and `is in` cannot stand in for bare `is`) instead of free-text containment, and drops the `for each` loop sample from `in_op`, which the `for_statement` entry already owns. |
| docs/GRAMMAR.md | +30 −18 | Corrected `record_literal` to the braces the parser reads (there is no leading `record` word) and recorded that the braces and fields must share one line; marked §4.2 `assignment`, §5.9 `conditional` and §5.10 `assignment_expr` Not Implemented; corrected §4.6's stale claim that `has x default 1` does not parse (it does; only `has x : number` is refused); changed the §4.5 `parameter` note from "in both forms" to the precise "in the annotated forms", and marked every partial note with a structured `(partial)` marker; added partial notes for the refused `isnt`, `&&` and `||` spellings so no documented alternative is backed only by a refused sample. The review round documents the implemented `%` spelling in `mod_op` and bare `is` in `eq_op`, resolves §4.8's undefined `set_statement` to `declaration` with EBNF sequence syntax, and removes the stale `// &&` and `// ||` comments from §5.7 and §5.8. The latest review round rewrites §5.3–§5.8 to reference `not_op`, `add_op`, `sub_op`, `mul_op`, `div_op`, `mod_op`, `eq_op`, `neq_op`, `lt_op`, `lte_op`, `gt_op`, `gte_op`, `in_op`, `and_op` and `or_op`, so `comparison` now derives bare `is`, `=` and every symbolic spelling from the operator production that owns it rather than hard-coding a subset. The round-2 review fix defines `in_op` as the two-word `'is in'` the parser actually reads (the bare `in` is only the loop keyword), so the `comparison` production no longer documents a bare-`in` membership the front end refuses. |
| tests/doc_blocks_runs.txt | +7 −7 | Moved the seven `docs/GRAMMAR.md` RUNS keys by +12 for the inserted notes and the record-literal restriction. |
| tests/doc_blocks_fragments.txt | +2 −2 | Moved the two `docs/GRAMMAR.md` fragment keys by +12. |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | +4 −0 | Records the open parser gaps (F-115-02 `isnt`, F-115-03 multiline record literal, F-115-04 `&&`/`||`) this phase documents but does not implement. |
| phases/phase-115/FINDINGS.md | +94 −0 | Out-of-scope findings with reproductions, per AGENTS.md § 1.7. |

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
| every_grammar_section_with_productions_has_a_conformance_entry | coverage: every section that writes a production (§1.1–§5.11, §6 and §7) keeps at least one production, and every production in it is matched by exactly one entry |
| every_grammar_section_keeps_its_expected_production_count | coverage: every section keeps its pinned production count, so a production deleted together with its conformance entry is reported even when the section stays non-empty |
| edge_a_production_deleted_with_its_conformance_entry_is_reported | missing input: deleting `break_statement` from §4.4 together with its entry leaves `problems` empty but is reported by the per-section count |
| edge_a_grammar_section_deleted_with_its_conformance_entry_is_reported | missing input: deleting a whole section together with its conformance entry leaves the existing checks green but is reported by the required-section coverage test |
| edge_a_new_production_documenting_a_refused_spelling_is_reported | failure assertion: the spelling a new production documents is refused (`is_err`), and the entry-less production is reported |
| every_parser_operator_and_keyword_is_documented | reverse coverage: every `Lexer::keywords()` spelling appears in a production, every punctuation spelling the lexer turns into an operator token appears in a production, and every known parser-accepted operator maps to the production that documents it |
| every_production_reference_resolves | coverage: every nonterminal a production references is either defined or on the known-external allowlist |
| edge_an_accepted_operator_missing_from_its_production_is_reported | malformed input: removing an accepted `%` spelling from `mod_op` is reported, pinning the reverse direction the review found missing |
| edge_a_missing_bare_is_spelling_is_reported | malformed input: removing the accepted bare `is` from `eq_op` is reported |
| every_expression_operator_is_composed_by_its_expression_production | coverage: every §1.5 expression operator production is referenced by the §5.3–§5.8 production that consumes it, and that production's samples accept every accepted spelling of the operator |
| edge_an_operator_production_not_composed_by_its_expression_is_reported | drift: a `comparison` that restates `'is equal to'` instead of referencing `eq_op` is reported |
| edge_an_expression_production_that_drops_an_accepted_operator_spelling_is_reported | drift: a `comparison` whose samples stop accepting bare `is` while `eq_op` still documents it is reported |
| edge_a_composed_comparison_operator_without_an_operand_is_refused | failure assertion: a composed comparison operator with no right-hand additive (`say 1 is`, `say 1 <`, `say 1 is in`) is refused (`is_err`) |
| edge_a_refused_trailing_comment_spelling_is_reported | malformed input: a `// &&` comment on `logical_and` is read and reported because no sample exercises it |
| edge_an_undefined_nonterminal_in_a_production_is_reported | malformed input: a production referencing an undefined nonterminal (`wibble`) is reported |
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
- `edge_every_not_implemented_production_is_refused` checked 25 Not Implemented samples; all were refused.
- The negative tests insert a production, a stale marker, and a stale `NotImplemented` entry into the real document/table and all are reported. A stale `NotImplemented` entry is now rejected for its accepted samples as well as its refused ones, and a blanket marker is rejected even when the entry also has a refused alternative.
- The resumed tests check sections 2, 4.1, 4.3 and 5 (all productions matched by exactly one entry), run every accepted sample through the parser and every refused sample through the whole front end, and add six more negative cases: an accepted sample the parser refuses, an entry naming no production, a Not Implemented entry with no refused sample, a restored `record` prefix, a stale marker that merely says "both forms", and an unrecognized production spelling.
- `every_grammar_section_with_productions_has_a_conformance_entry` pins all 30 sections that write a production, so a section that disappears cannot hide behind the whole-document production scan. The checked-in negative case removes §6 and its `function_literal` entry: `problems` is then empty because no orphan entry and no undocumented production remain, but the required-section guard reports section 6 missing. This closes the gap the four-section test left for §1, §3, §4.2, §4.4–§4.9 and §7.
- `every_grammar_section_keeps_its_expected_production_count` pins each section's production count independently of `SPECS`, so a production and its entry cannot be deleted together while the section stays non-empty. The checked-in negative case removes `break_statement` from §4.4 and its entry: `problems` is empty, but §4.4's count drops from 3 to 2 and the count guard reports it.
- The production scan counts every fenced line that looks like `name = rhs`, including uppercase, hyphenated and alternate-operator spellings, and asserts the parsed production count equals that candidate count. The literal scan covers every quoted word anywhere in a production, so reverting `record_literal` to the old `'record' '{' …` spelling fails the guard instead of passing on the `say {a: 1}` sample alone.
- The reverse direction is now checked too: `every_parser_operator_and_keyword_is_documented` requires every `Lexer::keywords()` word to appear in a production and every punctuation spelling the lexer turns into a single operator token to appear in a production. The operator spelling set is generated by lexing every one- and two-character combination of printable non-alphanumeric ASCII, not by a hand-written list, so a new punctuation operator cannot escape both the table and the grammar. `PARSER_OPERATORS` only pins the production that owns a known spelling. The accepted `%` sample (`say 5 % 2`), bare-`is` sample (`say 1 is 1`) and bare-`=` sample (`say 1 = 1`) pin the omissions this review found; `edge_an_accepted_operator_missing_from_its_production_is_reported` removes `%` from `mod_op`, `edge_a_missing_bare_is_spelling_is_reported` removes `is` from `eq_op`, and both prove the guard reports the omission.
- The composition direction is checked as well. `operator_composition_problems` pairs each §1.5 expression operator production with the §5.3–§5.8 production that consumes it, requires the consumer to reference the operator production, and requires the consumer's accepted samples to accept every accepted spelling the operator documents. This is the gap the review found: `eq_op` documented bare `is` but `comparison` neither referenced `eq_op` nor listed `is`. `edge_an_operator_production_not_composed_by_its_expression_is_reported` restates `'is equal to'` in place of the `eq_op` reference, and `edge_an_expression_production_that_drops_an_accepted_operator_spelling_is_reported` narrows `comparison`'s samples so bare `is` is no longer accepted; both are reported.
- Membership is now spelled the way the parser reads it. §1.5 defines `in_op = 'is in'`, and the `in_op` and `comparison` conformance entries refuse the bare `say 1 in [1]`, so the two-word form cannot stand in for a bare-`in` spelling and the documentation no longer promises a form the front end rejects.
- `every_production_reference_resolves` walks every nonterminal in every right-hand side and requires it to name a production or one of the documented external placeholders. `set_statement` (used by §4.8 but defined nowhere) is gone in favour of `declaration`; `edge_an_undefined_nonterminal_in_a_production_is_reported` pins the failure branch with `wibble`.
- Trailing `//` comments are no longer discarded. `trailing_comment_spellings` reads quoted and bare operator spellings from a line's comment and appends them to the production's documented literals, so `// ==`, `// !=`, `// <`, `// >`, `// <=`, `// >=` and `// modulo (same as '%')` each require a sample. The stale `// &&` and `// ||` comments are removed from §5.7 and §5.8 rather than left to claim a spelling the lexer refuses; `edge_a_refused_trailing_comment_spelling_is_reported` re-adds `// &&` in a doctored document and proves it is reported.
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
| malformed_input | Covered: the negative cases add a production with no entry, a production in an unrecognized spelling, a restored `record` prefix, a blanket marker on a production that parses (with and without a refused alternative, and one that merely says "both forms"), a `NotImplemented` entry whose accepted samples parse, an accepted sample the parser refuses, a refused sample the front end accepts, a documented literal no sample exercises, an accepted operator the document omits, and a production referencing an undefined nonterminal. |
| resource_limit | N/A: no unbounded loop, I/O or allocation is introduced; the document is read once. |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 724 passed, 0 failed |
| cargo test --lib --bins + all 168 fast integration suites | 3247 passed, 0 failed |
| cargo test --test keyword_reservation_test | 52 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-115 | pass |

The three long-pole suites (`differential_test`, `bootstrap_selfhost_test`, `bootstrap_ship_test`) and the doc tests are left to the dispatcher, which runs the canonical gate immediately after this phase; the counts above are the exact observed output of the suites run here. The preflight was run with `RBOPS_BASE_REF=027ebad` (the parent of this work) so the diff-hygiene checks see the phase diff rather than an empty one.

`RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-115` passed the manifest, report and diff-hygiene checks; the dispatcher harvests `phases/phase-115/REPORT.md` into the pipeline root before the canonical gate.

## Sections covered by the guard
All EBNF sections that contain productions are covered: §1.1–§1.5, §2.1, §3.1–§3.2, §4.1–§4.9, §5.1–§5.11, §6 and §7. This is now machine-checked by `REQUIRED_GRAMMAR_SECTIONS` in `every_grammar_section_with_productions_has_a_conformance_entry`, not merely asserted here. The audit therefore names no uncovered section; a section that loses all its productions already fails `cargo test`.

## Invariants touched
- None to the language surface. `docs/GRAMMAR.md` now tells the truth about forms the parser already refused, including the record literal's one-line restriction that the parser enforces; no `.rb`, `Value`, `Error`, keyword, `to … end`, `set x to …` or `say` behaviour changed.

## Known gaps / follow-ups
- `SPEC.md` still shows `set person to record { … }`; the parser reads `{ … }`. Recorded in `FINDINGS.md`.
- Record literals still parse only when the braces and fields share one line. `docs/GRAMMAR.md` now states that restriction and the conformance table pins the multiline refusal with a refused sample; the parser limitation remains and is queued as F-115-03 in the ledger. Recorded in `FINDINGS.md` §3.
- `docs/GRAMMAR.md` §1.5 still lists `isnt`, `&&` and `||` as operator spellings, and the front end still refuses all three. Each now carries a structured partial Not Implemented note and a refused sample. `isnt` is F-115-02 and `&&`/`||` are F-115-04 in the ledger. Recorded in `FINDINGS.md` §§2 and 4.
- The guard checks each production with accepted samples and also checks every quoted word anywhere in the production plus every top-level literal alternative (for example `neq_op`'s `is not`, `isnt` and `!=`). A whole alternative the front end still refuses, such as `isnt`, `&&` or `||`, is pinned by a refused sample and named by a partial Not Implemented note; a token inside a parsed production, such as a restored `record` prefix, must be read by an accepted sample. When a refused alternative starts parsing, its sample stops being refused and the guard fails until the table is updated.
