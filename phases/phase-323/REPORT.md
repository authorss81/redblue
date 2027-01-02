# Phase 323 — Add TOML writer, safe YAML & XML modules, and streaming JSON/CSV pull readers

## Reproduction

The finding reproduced on the baseline: `toml.stringify` was an unknown function,
`yaml` and `xml` were unknown modules, and `json.open_lines` / `csv.open_stream`
did not exist.

## What changed

| File | Lines | What |
|---|---|---|
| src/formats.rs | +1506 | Sorted deterministic `toml.stringify`; safe subset `yaml.parse`/`yaml.stringify` with custom-tag refusal, boundary-aware quote/comment scanning, duplicate-key rejection, and bounded alias expansion; safe `xml.parse`/`xml.stringify` with `DOCTYPE`/XXE refusal, entity-expansion cap, comments/CDATA/PIs, and sorted attribute output |
| src/stream.rs | +538 −33 | Unified streaming handle registry for `Files`, `Json`, `Csv`; `JsonReader` skipping blank lines with BOM handling and line-numbered errors; `CsvReader` state machine matching `csv.parse` quoting/trimming and CRLF handling; shared 1,048,576-byte record limit; deterministic cleanup on EOF, close, and error |
| src/vfs.rs | +91 −7 | Bounded `next_line_bounded` (CRLF stripped) and `next_raw_line_bounded` (preserves physical line ending for CSV streaming), native and wasm paths |
| src/runtime.rs | +46 | Dispatch arms for `toml_stringify`, `yaml_parse`, `yaml_stringify`, `xml_parse`, `xml_stringify`, `json_open_lines`, `json_next_item`, `json_close`, `csv_open_stream`, `csv_next_row`, `csv_close` |
| src/stdlib.rs | +90 −3 | Registered `xml` and `yaml` modules, new csv/json/toml/xml/yaml members, builtins, signatures, names, and effectful classifications |
| src/capability.rs | +11 | Filesystem read capability rows for `json.open_lines` and `csv.open_stream`; ambient effectful allowlist rows for next/close calls |
| src/repl/completer.rs, src/repl/editor.rs | +9 | Updated existing completion expectations to include the new `json` members |
| tests/formats_streaming_test.rs | +668 | 24 initial integration tests (31 total after the resumed fix rounds, all exercised on both the tree-walker and bytecode VM) |
| SPEC.md, README.md, SURVEY.md | +66 −16 | Documented all new modules/members/signatures and updated registry counts/citations |
| tests/stdlib_module_docs_test.rs, tests/stdlib_module_names_test.rs | +107 | Documented-call rows and module-program coverage for the new members/modules |
| tests/doc_blocks_runs.txt, tests/doc_blocks_fragments.txt, tests/doc_blocks_known_fail.txt | mappings | Remapped SPEC.md block line numbers after the new documentation examples |
| src/stream.rs, src/runtime.rs | +6 −0 | Strip a leading UTF-8 BOM in `csv.parse` and the streaming CSV reader so the first header cell matches on both paths |
| src/formats.rs | +20 −3 | Reject characters XML forbids in `xml.stringify` text and attribute values instead of emitting non-parseable XML |
| SPEC.md | +2 −2 | Documented CSV BOM stripping and XML stringify control-character refusal |
| tests/formats_streaming_test.rs | +66 | Added 3 resumed-work edge tests for CSV BOM parity, XML control-character refusal, and wrong-kind streaming handles |
| src/formats.rs, src/stream.rs | +40 −13 | Collapsed the redundant YAML numeric guard; added file path/line to JSON and CSV streaming errors and recorded CSV record start lines |
| src/formats.rs, tests/formats_streaming_test.rs | +120 | Added refusal tests for TOML/YAML non-finite and deep values, XML depth limit, and YAML plain-scalar colons; strengthened stream error assertions |
| src/formats.rs, tests/formats_streaming_test.rs | +120 | Replaced the per-attribute full-document clone in XML entity decoding with a linear attribute-text decoder sharing the expansion budget; rejected numeric character references outside the XML character set; added both-engine numeric-reference and invalid-attribute-name refusal tests |

## Tests added

| Test | Edge class covered |
|---|---|
| `edge_toml_stringify_round_trips_nested_values_deterministically` | round-trip, sorted tables/keys, nested tables, arrays, booleans, numbers |
| `edge_toml_stringify_refuses_non_record_and_nothing_values` | type mismatch / refusal assertion (`expect_err` on both engines) |
| `edge_toml_stringify_quotes_keys_and_strings_that_need_it` | empty/quoted/dotted keys, escapes, negative fraction |
| `edge_yaml_round_trips_mappings_sequences_and_scalars` | mappings, sequences, scalars, `nothing`, sorted key output |
| `edge_yaml_parses_anchors_and_refuses_alias_bombs` | bounded alias expansion and billion-laughs refusal |
| `edge_yaml_refuses_custom_tags_undefined_aliases_and_malformed_input` | unsafe tags, undefined aliases, malformed flow input |
| `edge_yaml_plain_scalars_keep_apostrophes_and_comments` | apostrophes in plain scalars, comments after plain scalars, apostrophes in flow sequences/mappings, quoted keys with `#` |
| `edge_yaml_refuses_duplicate_mapping_keys_with_line_number` | duplicate block and flow mapping keys refused with source line number |
| `edge_xml_round_trips_and_orders_attributes_deterministically` | deterministic sorted attributes, escaping, round-trip |
| `edge_xml_reads_comments_cdata_and_processing_instructions` | comments and PIs before/after/inside elements, CDATA text before/after children |
| `edge_xml_refuses_unterminated_comments_pis_and_cdata` | malformed unterminated comments, PIs and CDATA before/after/inside elements refused |
| `edge_xml_disables_doctype_xxe_and_unknown_entities` | `DOCTYPE`/XXE disabled, unknown entity and malformed XML refusal |
| `edge_xml_caps_entity_expansion` | entity-expansion resource cap |
| `edge_xml_stringify_refuses_bad_values_and_names` | invalid element record/name/attribute type refusal, including invalid attribute names refused on both engines |
| `edge_xml_rejects_numeric_character_references_outside_the_xml_charset` | `&#0;`, `&#1;`, `&#xB;`, `&#x0;` refused while valid decimal/hex references still decode, on both engines |
| `edge_json_open_lines_streams_values_and_closes_on_eof` | BOM, blank-line skipping, CRLF, EOF cleanup |
| `edge_json_open_lines_refuses_closed_handles_and_bad_arguments` | closed handle, forged handle, missing file refusal |
| `edge_json_stream_error_names_line_and_closes_the_handle` | malformed line names line 2 and finishes handle; subsequent `next` answers `nothing`, `close` succeeds, typed `catch error` |
| `edge_json_stream_processes_100k_rows_without_building_one_value` | 100k-row bounded streaming and checksum |
| `edge_json_stream_refuses_an_oversized_record` | >1 MiB record limit refusal |
| `edge_csv_open_stream_matches_csv_parse_for_quoted_and_multiline_fields` | CRLF, quoted commas/quotes/newlines, surrounding spaces, blank/last rows, parity with `csv.parse` |
| `edge_csv_stream_refuses_closed_handles_bad_arguments_and_overflow` | closed/forged handle, missing file, oversized record, unterminated quote refusal |
| `edge_csv_stream_error_finishes_the_handle_for_next_and_close` | CSV error finishes handle; subsequent `next_row` answers `nothing`, `close` succeeds |
| `edge_csv_stream_processes_100k_rows_and_releases_slots_at_eof` | 100k rows and 200 repeated open/drain cycles without leaking slots |
| `edge_stream_readers_reject_non_path_arguments` | wrong argument typing for both readers |
| `edge_csv_bom_is_stripped_for_parse_and_streaming` | UTF-8 BOM at file start stripped by both `csv.parse` and `csv.open_stream` |
| `edge_xml_stringify_rejects_control_characters` | XML-forbidden control characters refused in attributes and text |
| `edge_stream_readers_refuse_handles_of_another_kind` | JSON handle refused where a CSV handle is required and vice versa |
| `edge_toml_stringify_refuses_non_finite_and_deep_values` | TOML writer refuses NaN/±Infinity and values past the nesting limit |
| `edge_yaml_stringify_refuses_non_finite_and_deep_values` | YAML writer refuses NaN/±Infinity and values past the nesting limit |
| `edge_xml_refuses_depth_over_the_limit` | XML parse and stringify refuse values past the 128-level nesting limit |
| `edge_xml_parse_refuses_the_depth_limit` | XML parse depth limit through both engines |
| `edge_toml_and_yaml_stringify_refuse_deeply_nested_values` | TOML/YAML deep-value refusal through both engines |
| `edge_yaml_plain_scalar_with_colon` | plain scalars containing `:` (`http://…`, `12:30`) stay text while `key: value` maps |

The depth-refusal tests target distinct entry points rather than duplicating one
branch: `edge_toml_stringify_refuses_non_finite_and_deep_values`,
`edge_yaml_stringify_refuses_non_finite_and_deep_values`, and
`edge_xml_refuses_depth_over_the_limit` in `src/formats.rs` call the Rust writers
and parser directly, while `edge_xml_parse_refuses_the_depth_limit` and
`edge_toml_and_yaml_stringify_refuse_deeply_nested_values` execute Redblue
programs through both the tree-walker and bytecode VM.

### Edge-case matrix

| Row | Coverage |
|---|---|
| empty | Covered: empty keys (`""`), empty tables/arrays, empty CSV row, blank JSON Lines, empty XML attributes/children, empty `toml.stringify` refusal cases |
| singleton | Covered: scalar root YAML/JSON values, one-row/one-item streams, single XML element round-trip |
| boundary | Covered: exact sorted output ordering, BOM first-line handling, 100k rows, EOF next call returns `nothing`, explicit close, blank final line |
| out_of_bounds | Covered: >1,048,576-byte JSON line and CSV record refused, invalid/closed/forged handles refused |
| type_mismatch | Covered: non-record/`nothing` to TOML stringify, non-path readers, non-text XML attributes, wrong handle records |
| numeric_boundary | Covered: finite numbers/negative fractions/integers round-trip; non-finite values rejected by `edge_toml_stringify_refuses_non_finite_and_deep_values` and `edge_yaml_stringify_refuses_non_finite_and_deep_values`; non-representable values rejected by TOML parse rules |
| unicode | Covered: BOM stripping, escaped strings/newlines/quotes in TOML/YAML/XML, Unicode preserved through parse/stringify; XML name validation on emitted names |
| nesting_recursion | Covered: nested TOML/YAML containers, nested XML elements with depth guard (`edge_xml_refuses_depth_over_the_limit`, `edge_xml_parse_refuses_the_depth_limit`), TOML/YAML nesting refusals (`edge_toml_stringify_refuses_non_finite_and_deep_values`, `edge_yaml_stringify_refuses_non_finite_and_deep_values`, `edge_toml_and_yaml_stringify_refuse_deeply_nested_values`), YAML alias expansion bound |
| malformed_numeric_reference | Covered: XML numeric character references outside the XML character set (`&#0;`, `&#1;`, `&#xB;`, `&#x0;`) refused by `edge_xml_rejects_numeric_character_references_outside_the_xml_charset` on both engines |
| duplicate_missing_keys | Covered: duplicate TOML keys, YAML mapping keys and XML attributes refused with line/name, missing XML/YAML fields and undefined aliases refused |
| malformed_input | Covered: malformed JSON line names line number, unterminated YAML flow/CSV quote, unterminated XML comments/PIs/CDATA, broken XML tags, malformed TOML/XML values refused |
| resource_limit | Covered: 1 MiB per-record limit for JSON and CSV, XML entity-expansion cap, XML depth cap, YAML alias expansion node cap, repeated-open slot release test |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1239 passed, 0 failed |
| cargo test --test formats_streaming_test | 31 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |

## Invariants touched

- None. No existing language syntax, value variants, error variants, extension, or
  existing test expectations were weakened; new modules/members extend the
  standard library and new tests exercise both engines.

## Known gaps / follow-ups

- YAML support is deliberately the safe subset documented in SPEC.md (no custom
  tags, no arbitrary object construction, bounded aliases).
- XML support is deliberately a safe element/attribute/text subset (no external
  DTD/XXE resolution, capped entity expansion) as required by the phase.
