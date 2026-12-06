# Phase 144 — Add Structured Doc-Comment Extractor & Markdown API Generator (`rb doc`)

## What changed
| File | Lines | What |
|---|---|---|
| src/doc.rs | +227 | New extractor: validates source with the lexer/parser, maps `///` blocks to declarations by line, renders deterministic Markdown |
| src/lib.rs | +22 −0 | Registers `pub mod doc`, adds `rb doc <file>`, bare `rb doc` guidance, and the help line |
| tests/doc_test.rs | +426 | Twenty tests covering signatures, prose, objects, extends, defaultless fields, bare `to` methods, doc association across comments, doc markers inside strings, merged doc runs before a declaration, Unicode, malformed input, determinism, valid/invalid CLI runs, bare-command guidance, and a missing file |
| src/parser.rs | +16 −4 | Tracks whether a method used `can` so `rb doc` and the formatter render the spelling that was written |
| src/formatter.rs | +4 −2 | Formats bare `to` object methods without inventing `can` |
| src/interpreter.rs | +2 −0 | Ignores the new `has_can` field when executing methods |
| src/bytecode/codegen.rs | +1 −0 | Ignores the new `has_can` field when compiling methods |
| tests/formatter_test.rs | +34 −0 | Covers bare `to` object methods and `can`-spelled methods |
| NATIVE.md | +2 −2 | Updated the `src/lib.rs` line citations shifted by the new module and CLI arms |
| src/bytecode/format.rs | +7 −7 | Updated the same hard-coded line citations the native study test asserts |

## Tests added
| Test | Edge class covered |
|---|---|
| doc_generates_signatures_and_prose | happy path: module, constant, function, prose |
| doc_renders_object_fields_and_methods | nesting: object fields and methods |
| doc_renders_object_extends_clause | object `extends` signature and prose |
| doc_renders_field_without_default | defaultless `has` field signature |
| edge_blank_line_breaks_doc_association | blank line detaches a doc block from the declaration |
| edge_ordinary_comments_between_prose_and_declaration_are_skipped | ordinary `//` comments between prose and declaration keep the association |
| edge_second_doc_run_before_declaration_is_merged | a second `///` run before the declaration is merged with the first instead of overwriting it |
| edge_four_slashes_is_not_documentation | `////` banner is not documentation |
| edge_undocumented_items_are_marked | undocumented items still listed and marked |
| doc_renders_bare_to_method_without_inventing_can | bare `to` method inside an object keeps its written spelling |
| edge_doc_after_multiline_string_is_still_recognised | doc block after a multiline string stays associated |
| edge_doc_markers_inside_multiline_string_are_not_documentation | `///` inside a multiline string is not documentation |
| edge_empty_source_has_only_the_header | empty input |
| edge_unicode_docstrings_are_preserved | unicode / CJK / emoji |
| edge_malformed_source_is_rejected | malformed input (unclosed `end`) |
| doc_success_prints_markdown_and_exits_zero | valid file through the CLI: Markdown on stdout, status success |
| doc_output_order_is_repeatable | determinism / repeatable source order |
| edge_missing_file_reports_a_named_error | resource: missing file through the CLI, naming the path |
| edge_bare_doc_reports_guidance | bare `rb doc` exits non-zero with file guidance |
| edge_cli_malformed_source_reports_doc_error | malformed source through the CLI exits non-zero with `Doc error:` |

## Test requirements matrix
- empty — covered by `edge_empty_source_has_only_the_header`
- singleton — covered by `doc_generates_signatures_and_prose` (one constant, one documented function)
- boundary — covered by `doc_output_order_is_repeatable`, `edge_blank_line_breaks_doc_association`, and `edge_four_slashes_is_not_documentation`
- out_of_bounds — N/A: the extractor walks parsed statements, not indexed collections
- type_mismatch — N/A: no runtime values are interpreted; source is validated by the parser
- numeric_boundary — N/A: numbers appear only inside signature text, never evaluated
- unicode — covered by `edge_unicode_docstrings_are_preserved`
- nesting_recursion — covered by `doc_renders_object_fields_and_methods`, `doc_renders_object_extends_clause`, and `doc_renders_field_without_default`
- duplicate_missing_keys — covered by `edge_second_doc_run_before_declaration_is_merged`: multiple `///` runs keyed to the same declaration line are merged, so no prose is lost to a key collision
- malformed_input — covered by `edge_malformed_source_is_rejected` and `edge_four_slashes_is_not_documentation`
- resource_limit — covered by `edge_missing_file_reports_a_named_error`

## Gates
| Gate | Result |
|---|---|
| cargo fmt --check | pass |
| cargo clippy -- -D warnings | pass |
| cargo test --lib | 804 passed, 0 failed |
| cargo test --test doc_test | 20 passed, 0 failed |
| cargo test --test formatter_test | 77 passed, 0 failed |
| rbops/verify.sh | pass (PREFLIGHT CLEAN) |

## Invariants touched
- None. The language surface, `Value`, and `Error` variants are unchanged.

## Known gaps / follow-ups
- `rb doc` documents one file at a time; directory walking and cross-module links are not part of this phase.
- Field defaults are rendered as `...` rather than the expression text, because the extractor does not re-render AST expressions.
