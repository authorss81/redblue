# Phase 113 — Mark the type system as not implemented, or implement the annotations GRAMMAR.md §2 promises

## What changed
| File | Lines | What |
|---|---|---|
| docs/GRAMMAR.md | +42 −3 | §2.1 and the five annotation-bearing productions (`declaration` for `set`/`constant`, `function_decl`, `parameter`, `property_decl`) now carry Not-implemented notes in the same shape §4.3 uses for `when_statement`. The notes name `needs`, `gives`, `default`, `list`, `record` and `function` as ordinary identifiers. |
| SPEC.md | +46 | "Complex Types", "Type Inference", "Explicit Types" and "Type Annotations" now say they are not implemented, name the exact refusals, and point at the grammar notes and the pinning test. |
| tests/type_annotation_test.rs | +1019 (new) | Pins the notes and the refusals: every annotated form is refused with a position, every marked production carries its note, every literal word in a marked production is either reserved or named in its note, the `Complex Types` examples fail exactly as SPEC.md states, a bare name stays unchecked across runtime types, and the bare forms still run. A negative test injects an unnamed literal and requires the drift check to report it. |
| tests/doc_blocks_runs.txt, tests/doc_blocks_fragments.txt, tests/doc_blocks_known_fail.txt | line numbers | Blocks moved by the added prose; each entry moved with its block, and the classification is unchanged. |
| tests/doc_blocks_test.rs | +4 −2 | The `when` marker check now finds the nearest `NOT IMPLEMENTED` note before the production instead of assuming the first marker in the whole document is `when`'s. |
| phases/phase-113/FINDINGS.md | +69 (new) | Adjacent, out-of-scope grammar/doc drift (`record` literal, `isnt`) and a note on implemented words that are not reserved. |

Nothing in `src/` changed: this phase chose the honest documentation route
offered by its goal, so no annotation was implemented and no language behaviour
changed.

## Tests added
| Test | Edge class covered |
|---|---|
| `every_type_annotation_the_grammar_promises_is_refused` | failure / malformed input: present, malformed and doubled annotations on all five hosts are refused with a position |
| `the_rejection_of_an_annotation_names_what_it_wanted` | failure / error-message drift: exact message and line/column pinned |
| `edge_needs_gives_and_list_of_are_ordinary_identifiers_the_analyzer_names` | boundary / naming: `needs`, `gives`, `list`, `record`, `number`, `text` are bindable identifiers, while the type forms are refused |
| `every_annotated_production_carries_a_not_implemented_note` | documentation drift: each of the five productions still carries its note |
| `the_type_expression_block_carries_a_not_implemented_note` | documentation drift: §2.1 and its chapter carry the note |
| `every_word_a_marked_production_spells_as_a_literal_is_reserved_or_named_in_its_note` | documentation drift: `needs`/`gives`/`default` cannot reappear as unmarked literals |
| `edge_an_unnamed_literal_in_a_marked_production_is_reported` | failure / negative control: the drift check reports a bogus literal the note does not name |
| `every_spec_section_that_shows_type_syntax_says_it_is_not_implemented` | documentation drift: SPEC type sections and every whole-form promise say Not implemented |
| `edge_the_bare_form_of_every_annotated_declaration_still_runs` | singleton / boundary: the same five hosts without annotations still parse and print the expected value |
| `edge_annotation_absent_present_malformed_and_doubled_on_all_five_hosts` | malformed / doubled / type-boundary matrix across `set`, `constant`, `parameter`, `has`, function declaration |
| `edge_a_malformed_annotation_returns_an_error_rather_than_panicking` | failure: `parser::parse` returns `Err` with the exact message and position instead of accepting or aborting |
| `edge_annotation_is_refused_with_crlf_line_endings` | malformed input / line endings: CRLF does not change the refusal or its line |
| `edge_annotation_on_a_unicode_identifier_is_refused` | unicode: a Unicode name is still an identifier, and its annotation is refused at the colon |
| `edge_a_constant_annotation_returns_an_error` | failure: the `constant` annotation is a returned `Err`, not an abort |
| `edge_the_complex_type_examples_are_refused_exactly_as_spec_says` | failure / documentation drift: each `Complex Types` example, including both list examples, is refused with the message and the column the test pins |
| `edge_a_bare_name_is_not_type_checked_across_runtime_types` | type mismatch / empty: a bare name holds number, text, `yes` and `nothing` because no annotation is implemented |
| `edge_an_annotation_on_a_later_line_reports_its_own_line` | boundary: an annotation on line 3/4/5 is refused at that line and column |

The doc-block suite keeps every documentation block classified exactly once and
runs every RUNS block, so the moved blocks remain verified.

## Test requirement matrix
| Row | Covered / N/A |
|---|---|
| empty | N/A — the change is documentation plus refusal pinning; an empty annotation is covered by `edge_annotation_absent_present_malformed_and_doubled_on_all_five_hosts` (malformed `set x : to 1`). |
| singleton | covered by `edge_the_bare_form_of_every_annotated_declaration_still_runs` (one declaration/parameter/property each). |
| boundary | covered by `the_rejection_of_an_annotation_names_what_it_wanted` (line/column of the annotation). |
| out_of_bounds | N/A — no index or collection behaviour changes. |
| type_mismatch | covered by the annotated-vs-bare matrix; a type annotation is itself the type-mismatch channel here. |
| numeric_boundary | N/A — no numeric behaviour changes. |
| unicode | covered by `edge_annotation_on_a_unicode_identifier_is_refused` (a Unicode identifier keeps its annotation refusal). |
| nesting_recursion | N/A — no call or nesting behaviour changes. |
| duplicate_missing_keys | N/A — no record/object lookup behaviour changes; `has` is covered only as syntax refusal. |
| malformed_input | covered by the malformed and doubled annotations on all five hosts. |
| resource_limit | N/A — no resource-producing behaviour changes. |

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --all-targets` | pass: 3348 passed, 0 failed, 0 ignored (89 suites) |
| `../rbops/verify.sh phase-113` | pass: all checks green, including the report, fmt, clippy, `cargo test` 3348 passed/0 failed, doc/examples sweep, diff hygiene, quota 3 rust/3, edge 3, failure-asserting 2, no skips. |

## Invariants touched
- None. No `.rb` grammar, value variant, error variant or existing test was changed; the documents now state the type syntax is unimplemented.

## Known gaps / follow-ups
- `record_literal` in `docs/GRAMMAR.md` §1.4 has the same defect and is out of
  scope here → `phases/phase-113/FINDINGS.md` §1.
- `isnt` in §1.5/§5.6 is grammatically spelled but not read by the parser →
  `FINDINGS.md` §2.
