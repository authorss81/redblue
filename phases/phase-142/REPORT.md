# Phase 142 — Implement Zero-Dependency `tui` Standard Library Module

## What changed
| File | Lines | What |
|---|---|---|
| src/tui.rs | +468 | New zero-dependency renderers: frame, hsplit, vsplit, gauge, list, select, poll_key |
| src/lib.rs | +1 | Declares the `tui` module |
| src/stdlib.rs | +60 | Registers `tui` in MODULES/MODULE_MEMBERS/builtins/BUILTIN_NAMES/signatures and dispatches it from the shared builtin resolver |
| src/bytecode/format.rs | +8 −8 | Re-anchors citation line numbers shifted by the new module declaration |
| tests/tui_module_test.rs | +317 | 19 tests across both engines, including 12 `edge_*` failure tests |
| tests/stdlib_module_docs_test.rs | +35 | Seven answerable-builtin rows for the `tui` members |
| tests/stdlib_module_names_test.rs | +5 | Documented-call row for `tui` |
| tests/doc_blocks_runs.txt | +3 −2 | Classifies the new SPEC.md block and re-anchors the two shifted blocks |
| SPEC.md | +32 | `### tui` section documenting every member and its refusals |
| README.md | +20 | `### TUI` section documenting every member |
| SURVEY.md | +8 −7 | Names the module, updates the registry counts and moved citations |
| NATIVE.md | +7 −7 | Re-anchors citations shifted by the new module declaration |

## Tests added
| Test | Edge class covered |
|---|---|
| tui_frame_renders_a_box | singleton / boundary (height 2, inner width 1) |
| tui_hsplit_and_vsplit_compose_frames | nesting / composition |
| tui_gauge_covers_zero_half_and_full | empty/zero, boundary, numeric boundary |
| tui_list_marks_the_selected_option | boundary indices 0 and len-1 |
| tui_select_wraps_and_leaves_unknown_keys_alone | boundary wrap, singleton, unknown key |
| tui_poll_key_is_empty_when_there_are_no_events | empty input, unicode key |
| edge_tui_frame_refuses_negative_fractional_and_tiny_dimensions | out of bounds, type mismatch, malformed input (newline title) |
| edge_tui_frame_refuses_dimensions_beyond_the_resource_ceiling | resource limit |
| edge_tui_gauge_refuses_out_of_range_ratios | numeric boundary, type mismatch |
| edge_tui_list_refuses_empty_options_and_out_of_range_selection | empty, out of bounds, type mismatch, malformed input |
| edge_tui_select_refuses_empty_options_and_bad_keys | empty, out of bounds, type mismatch, malformed input |
| edge_tui_hsplit_refuses_a_negative_gap_and_pads_short_blocks | out of bounds, singleton |
| edge_tui_hsplit_refuses_rendering_past_the_output_ceiling | resource limit (output-size amplification) |
| edge_tui_vsplit_refuses_non_text_blocks | type mismatch |
| edge_tui_vsplit_refuses_rendering_past_the_output_ceiling | resource limit (byte-sum output ceiling) |
| edge_tui_poll_key_refuses_a_non_list_and_a_non_text_event | type mismatch, malformed event past index 0 |
| edge_tui_list_and_select_accept_an_index_past_the_dimension_ceiling | resource boundary, long list |
| edge_tui_truncates_a_unicode_title_by_display_columns | unicode, display-column truncation |
| tui_frame_counts_double_width_glyphs_as_two_columns | unicode, wide glyph alignment |

## Coverage matrix
- empty — covered by `tui_poll_key([])`, `tui.list([], …)` and `tui.select([], …)` refusals.
- singleton — covered by one-cell gauge, one-option list/select, one-character frame.
- boundary — covered by zero/full gauge ratios, list index 0 and len-1, frame minimum dimensions.
- out_of_bounds — covered by negative/too-large dimensions, gauge ratio outside 0..1, list/select selection.
- type_mismatch — covered by non-text title, non-number ratio, and non-text options/keys/events on both list and select.
- numeric_boundary — covered by ratio 0, 0.5, 1, and fractional/negative dimensions.
- unicode — covered by a multi-byte title truncated by display columns, a CJK frame that keeps the border aligned, and a unicode polled key.
- nesting_recursion — N/A: these are pure renderers with no closures, user calls, or recursion.
- duplicate_missing_keys — N/A: the module accepts no records.
- malformed_input — covered by a multi-line or carriage-return list option, a multi-line frame title, a carriage-return select option, a non-text polled event at index 0, and a non-text event past index 0.
- resource_limit — covered by the 1024-column/row dimension ceiling, the 4 MiB split-output ceiling (`hsplit` checks row count times block widths, while `vsplit` checks the sum of both block lengths), and a list selection index that may exceed 1024 when the list is longer.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 804 passed, 0 failed |
| cargo test --test tui_module_test | 19 passed, 0 failed |
| cargo test --test stdlib_module_docs_test | 90 passed, 0 failed |
| cargo test --test stdlib_module_names_test | 22 passed, 0 failed |
| cargo test --test stdlib_gap_survey_test | 6 passed, 0 failed |
| cargo test --test bytecode_docs_test | 21 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-142 | PREFLIGHT CLEAN (diff-based checks; full build gate run by dispatcher) |

The full `cargo test --all-targets` suite was deliberately not run locally per
the resume instructions; the dispatcher runs the full `verify.sh` gate next.
The merge with newer `main` also adapted `src/tui.rs` to the new
`Value`/`ValueKind` split and re-anchored the `NATIVE.md`/`SURVEY.md` citations.

## Invariants touched
- None. The `.rb` extension, `say`, `set`, `end`-terminated blocks, the `Value`
  variants and the `Error` variants are unchanged. `tui` is a new stdlib module
  and adds no keyword or grammar.

## Known gaps / follow-ups
- `tui.poll_key` is the mockable poll: it reads a caller-supplied event list and
  answers `nothing` when empty. A real terminal reader is deliberately absent so
  rendering stays deterministic and tests never block; a future phase can add a
  non-blocking OS reader behind the same answer shape.
