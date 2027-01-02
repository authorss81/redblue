# Phase 330 — Full LSP 3.17 JSON-RPC stdio server (`rb lsp`)

## Reproduction before the change

| Command | Observed |
|---|---|
| `./target/debug/rb lsp </dev/null` | `Error: IoError: No such file or directory (os error 2)` and exit `1` — `lsp` was treated as a source file, not a subcommand. |

## What changed
| File | Lines | What |
|---|---|---|
| src/lsp_server.rs | +5213 (new file) | Content-Length framed JSON-RPC 2.0 stdio server: initialize/capabilities (rejects a second initialize with -32600), RFC 3986-safe file URI conversion with path-normalized open-document keys (including canonicalizing the nearest existing ancestor for files not yet on disk so keys stay stable after save) so encoding/authority spelling variants resolve to the same document, UTF-16 position translation that rejects columns past line end, incremental didOpen/didChange/didClose diagnostics (malformed didOpen including missing/non-object `textDocument` and missing/non-string `uri` rejected and logged without replacing the document, malformed didChange missing/non-array `contentChanges`, missing/non-string `uri`, unknown/unopened document URI, and non-increasing `version` rejected and logged, `range: null` full replace, `didSave` republishes only open documents and logs unopened/malformed URIs, `didClose` logs malformed/unopened input and clears diagnostics only for a document it removed, rejected changes mark the document desynchronized and publish only the desynchronized diagnostic on the document itself without a stale `version` or stale analysis diagnostics, all content-dependent requests including hover/formatting/rename/codeAction and deferred workspace scans (`workspace/symbol`, incoming/outgoing calls, cross-file rename) return `-32602` naming the request until a full-text resync arrives), 1 MiB document analysis cap on didOpen/didChange and 256 open-document cap, invalid non-object/batch JSON-RPC messages answered with `-32600` and `id: null`, diagnostics serialized against a single `ByteMap` per publish (binary-searched line starts, no per-diagnostic document rescans), hover, signatureHelp, definition/references/completion, documentSymbol (unopened documents return -32602), workspace/symbol, prepareRename/rename across open and closed workspace files using the scope-aware reference predicate and restricting cross-file fallback edits to files that import the origin module, inlayHint, semanticTokens/full from a single analysis pass with correct builtin-shadowing classification and UTF-16 lengths, codeAction quick-fixes located from each diagnostic's own range and filtered by `context.only`, formatting honouring `options.tabSize`/`options.insertSpaces`, prepareCallHierarchy/incomingCalls/outgoingCalls with scope-aware resolution of same-named methods; bounded 8 KiB header framing with malformed-header and >32 MiB body errors; workspace reads restricted to regular files inside the workspace root with per-file/total-byte budgets |
| src/formatter.rs | +27 −4 | `Formatter::set_indentation` lets the LSP formatting request honour `options.tabSize` and `options.insertSpaces` while keeping the canonical 4-space default |
| src/lsp.rs | +16 | `token_definition_kinds` exposes one-pass token classification for semantic tokens |
| src/lib.rs | +8 | Registered `lsp_server` module, added `rb lsp` CLI arm, documented it in `print_help` |
| tests/lsp_server_test.rs | +1920 (new file) | End-to-end spawned `rb lsp` transcript tests covering the advertised capabilities listed below, including exact semantic token deltas, definition/references/completion shapes, duplicate initialize rejection, closed-file rename, scope-aware call hierarchy, `$/cancelRequest` handling, duplicate-occurrence quick fixes, null didChange ranges, URI spelling normalization, out-of-line column rejection plus full-text resync, desynchronized request rejection plus resync, codeAction `context.only` filtering, formatting tabSize/insertSpaces options, unopened-document errors and malformed/oversized framing |
| Cargo.toml | +1 −1 | `serde_json` moved from dev-dependencies to dependencies for JSON-RPC parsing |

## Tests added
| Test | Edge class covered |
|---|---|
| `lsp_server_speaks_jsonrpc_and_shuts_down_cleanly` | end-to-end capabilities, diagnostics, hover doc comments, signature help, document/workspace symbols, semantic tokens, inlay hints, unused-variable quick fix, formatting, clean shutdown/exit |
| `lsp_server_renames_across_open_documents_and_refuses_reserved_names` | cross-document atomic rename, prepareRename, refusal of keyword and builtin renames, invalid newName rejection |
| `lsp_server_translates_utf16_positions_and_incremental_changes` | unicode / astral emoji UTF-16 offsets, incremental range edits, didChange diagnostics, didClose clearing diagnostics |
| `lsp_server_offers_unused_import_typo_and_call_hierarchy_actions` | unused import removal, unused variable prefix, typo suggestion replacement, prepare/incoming/outgoing call hierarchy |
| `lsp_server_reports_protocol_errors_for_bad_input` | unknown method error -32601; hover/semanticTokens/formatting on an unopened document return -32602; malformed JSON decode error |
| `edge_lsp_server_rejects_malformed_json_frame_without_crashing` | malformed framed JSON returns -32700 parse error and server continues serving |
| `edge_lsp_server_handles_empty_document_and_out_of_bounds_positions` | empty document requests, out-of-bounds position returns null without panic |
| `edge_lsp_server_rename_skips_locally_bound_identifier_in_other_document` | cross-file rename edits importing callers, leaves locally bound same-name identifiers untouched, and skips files that do not import the origin module |
| `edge_lsp_server_exit_without_shutdown_returns_nonzero` | exit before shutdown returns non-zero with a logged reason |
| `edge_lsp_server_rejects_out_of_range_incremental_change` | out-of-range and reversed didChange ranges are rejected, logged via window/logMessage, document requests return `-32602` naming the request while desynchronized, diagnostics republish the desync state without a stale version, and a full-text resync restores commands |
| `edge_lsp_server_rejects_bad_hint_and_action_ranges_and_filters_actions` | invalid inlayHint/codeAction ranges return -32602; code actions filtered to requested range |
| `lsp_server_treats_null_change_range_as_full_document_replace` | explicit `range: null` didChange replaces the whole document instead of being dropped |
| `edge_lsp_server_code_actions_target_the_diagnostic_occurrence` | quick-fix edits target the diagnostic's own line/column when the identifier occurs earlier in the file or the unused name appears as a substring (`set e`) |
| `edge_lsp_server_rejects_malformed_and_oversized_headers` | clean EOF exits 0; oversized unterminated header, header without colon, missing Content-Length, truncated headers, and a Content-Length one byte over the 32 MiB cap rejected before allocation with a non-zero status |
| `lsp_server_definition_references_and_completion_match_advertised_shapes` | definition returns the function name range and `null` off-identifier; references include declaration and call and return `[]` out of range; completion advertises functions with kind 1 |
| `edge_lsp_server_rejects_second_initialize_request` | a second `initialize` returns `-32600` `server already initialized`, and the server still shuts down cleanly |
| `lsp_server_renames_callers_in_closed_workspace_files` | cross-file rename produces edits for a closed workspace caller file found via the bounded workspace scan |
| `lsp_server_call_hierarchy_distinguishes_same_named_methods` | prepare/incoming/outgoing calls resolve same-named methods by enclosing `object`/`module` scope and selection range |
| `lsp_server_emits_exact_semantic_token_deltas_with_utf16_lengths` | exact delta-encoded token stream for keywords, variables, numbers, and an astral emoji string |
| `lsp_server_accepts_cancel_notification_and_keeps_serving` | `$/cancelRequest` notification is accepted and the server continues answering requests |
| `lsp_server_matches_documents_across_uri_encodings` | didOpen with percent-encoded URI is served for decoded and `localhost`-authority spellings across hover/definition/rename/semanticTokens/formatting/documentSymbol |
| `edge_lsp_server_rejects_out_of_line_character_and_requires_full_resync` | character offset past line end is rejected and logged, a follow-up incremental change is refused while desynchronized, and a full-text change restores document content/diagnostics/symbols |
| `lsp_server::tests::edge_utf16_col_rejects_columns_past_line_end` | end-of-line UTF-16 offset accepted, one unit past and far-past offsets rejected by both converter and range parser |
| `lsp_server::tests::edge_rename_fallback_skips_property_and_shadowed_local` | rename fallback ignores files that do not import the origin module, non-call bare names, dot-properties, and locally bound names, while still renaming imported callers (bare and qualified) |
| `lsp_server::tests::edge_semantic_tokens_classifies_shadowed_builtin_as_variable` | a local variable shadowing a builtin (`set round to 1`) is classified as a variable while an unshadowed builtin call remains a function |
| `lsp_server::tests::edge_rename_rejects_reserved_or_invalid_new_name` | reserved (`end`), malformed (`not valid`), and empty rename targets return `-32602` errors without editing the document |
| `lsp_server::tests::semantic_tokens_scales_to_generated_large_document` | generated ~2000-assignment document under cap produces >10k semantic tokens from a single analysis pass |
| `lsp_server::tests::edge_semantic_tokens_caps_oversized_document` | document over the 1 MiB semantic-token cap returns an empty token list |
| `lsp_server::tests::edge_did_open_rejects_malformed_text_and_version` | didOpen with non-string text or missing/string version is logged and does not replace or insert a document |
| `lsp_server::tests::edge_did_open_rejects_missing_text_document_and_non_string_uri` | didOpen with missing/non-object `textDocument` or non-string `uri` is logged with distinct messages and inserts no document or disturbs an existing open document |
| `lsp_server::tests::edge_did_change_rejects_missing_or_non_array_content_changes` | didChange without an array `contentChanges` is logged, marks the document desynchronized, keeps the old text/version, omits `version` from rejection diagnostics, and accepts a full-text resync |
| `lsp_server::tests::edge_did_change_rejects_missing_or_non_integer_version` | didChange with a missing or string version is logged without advancing text/version, marks the document desynchronized, and preserves rejection diagnostics without a version |
| `lsp_server::tests::edge_did_change_rejects_non_increasing_version` | didChange whose version is equal to or lower than the current version is rejected and logged, leaving text/version intact and requiring a later higher-version resync |
| `lsp_server::tests::edge_did_open_rejection_marks_existing_document_desynced` | a rejected replacement didOpen keeps the earlier document, marks it desynchronized with a desync diagnostic, refuses incremental changes, and accepts a full-text resync |
| `lsp_server::tests::edge_desynced_document_rejects_content_requests_until_resync` | hover/formatting/documentSymbol/rename/codeAction return `-32602` naming the request while desynchronized (no stale edits), the document carries a desync diagnostic, and a full-text resync restores documentSymbol |
| `lsp_server::tests::edge_did_change_logs_missing_uri_and_unknown_document` | didChange with missing/non-string `uri` or an unknown URI is logged via `window/logMessage` without diagnostics or disturbing open documents |
| `lsp_server::tests::edge_did_save_logs_unopened_document_and_republishes_open_document` | didSave republishes diagnostics with version for an open document, and logs without publishing for unopened or malformed URIs |
| `lsp_server::tests::edge_workspace_scans_reject_when_any_open_document_is_desynchronized` | desynchronized document emits only the desync marker (no stale analysis), and workspace/symbol, rename, incomingCalls, outgoingCalls return `-32602` naming the request |
| `lsp_server::tests::edge_did_open_caps_document_size_and_open_document_count` | oversized didOpen and didChange growth are rejected and logged, the open-document cap rejects new URIs while allowing replacement, and versions do not advance on rejected changes |
| `lsp_server::tests::edge_handle_responds_to_non_object_and_batch_messages` | JSON non-objects and batch arrays return `-32600` with `id: null`; requests missing a method echo their id or null |
| `lsp_server::tests::edge_deeply_nested_document_is_diagnosed_without_overflow` | deeply nested expressions beyond the parser depth guard return diagnostics rather than overflowing |
| `lsp_server::tests::edge_decode_rejects_malformed_json` | `decode_message` returns `Err` on malformed input |
| `lsp_server::tests::utf16_columns_count_astral_characters_as_two_units` | UTF-16 conversion counts an astral emoji as two code units |
| `lsp_server::tests::edge_workspace_scan_respects_file_count_byte_and_total_caps` | workspace scan enforces file-count, per-file byte, and total-byte budgets |
| `lsp_server::tests::edge_workspace_symbol_cap_limits_results` | workspace/symbol stops at the configured symbol cap |
| `lsp_server::tests::uri_round_trips_reserved_and_unicode_bytes` | URI encoding/decoding round-trips spaces, brackets, braces, `#`, `?`, percent escapes and emoji; parses localhost, UNC authority, and Windows drive URIs |
| `lsp_server::tests::edge_scan_skips_open_document_with_different_uri_encoding` | an open document encoded differently from the disk path is not scanned twice |
| `lsp_server::tests::edge_workspace_file_reads_reject_special_oversized_and_outside_files` | `/dev/zero`, directories, oversized files, and paths outside the workspace root are rejected by bounded reads and outgoing calls |
| `edge_lsp_server_honours_code_action_only_filter_and_formatting_indentation` | `context.only` filters quickfix actions, `tabSize` changes space indentation, and `insertSpaces: false` emits tabs |
| `lsp_server::tests::edge_path_key_is_stable_before_and_after_file_creation` | not-yet-created paths with `..` normalize to the same key before and after the file appears |
| `lsp_server::tests::edge_path_key_resolves_symlinked_ancestor_for_missing_file` | a missing file under a symlinked directory resolves to the canonical ancestor and stays stable after creation |
| `lsp_server::tests::edge_did_close_logs_malformed_and_unopened_without_publish` | malformed and unopened didClose are logged without diagnostics; closing an open document clears its diagnostics once |

## Edge-case matrix
- **empty** — covered: empty document hover/symbols/tokens/formatting (`edge_lsp_server_handles_empty_document_and_out_of_bounds_positions`).
- **singleton** — covered: single-document and single-reference flows in hover/rename/formatting; one-parameter call signature help.
- **boundary** — covered: rename at first/last character of identifier, UTF-16 boundary after emoji, line-end didChange ranges.
- **out_of_bounds** — covered: line 99 character 999 hover returns null; missing document returns JSON-RPC error; no panic.
- **type_mismatch** — N/A: the JSON-RPC server validates parameter shapes and returns -32602; typed Redblue values are not part of LSP transport.
- **numeric_boundary** — N/A: issues are line/character integers; out-of-range clamping and astral UTF-16 unit spacing are covered under boundary/unicode.
- **unicode** — covered: emoji and accented `café` on the same line, both hover and incremental edits; semantic tokens emit UTF-16 lengths.
- **nesting_recursion** — covered: nested call arguments in signatureHelp/inlay hints and nested function blocks in call hierarchy; deeply nested expressions are diagnosed without stack overflow via the parser depth guard; workspace scan depth capped.
- **duplicate_missing_keys** — covered: missing document/position fields, missing/non-object `textDocument`, missing/non-string `uri`, missing/non-array `contentChanges`, and non-increasing `version` return JSON-RPC errors or logged rejections; duplicate rename edits are deduplicated.
- **malformed_input** — covered: malformed JSON frames return -32700; non-object JSON and batch arrays return -32600 with `id: null`; malformed Content-Length, missing colon headers, missing Content-Length, truncated headers, and a body over the 32 MiB cap are rejected with a non-zero exit; unknown methods return -32601; duplicate initialize returns -32600; malformed didOpen text/version/textDocument/uri is rejected and logged; malformed didChange `contentChanges`, non-increasing versions, and columns past line end are rejected, requiring a full-text resync while all content-dependent requests return -32602 with the request name.
- **resource_limit** — covered: headers capped at 8 KiB and Content-Length at 32 MiB (checked before allocation); documents over 1 MiB are rejected on didOpen/didChange and skipped by diagnostics/semantic tokens, with at most 256 open documents; parser nesting depth guards bound deeply nested input; workspace reads require regular files contained in the canonical workspace root, capped at 2000 files / 2 MiB each / 32 MiB total per request (read one file at a time via bounded `Read::take`) / 500 symbols; caps are unit-tested with injected limits, and `/dev/zero` plus outside-root paths are rejected.

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 1273 passed, 0 failed |
| cargo test --test lsp_server_test | 23 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-330" | preflight clean (full build/test gate runs in dispatcher) |

## Invariants touched
- None of the language syntax, `Value` variants, error enum or `.rb`/`.rbl` extension rules changed.
- `rb lsp` is now a valid subcommand; all previous CLI commands keep their existing dispatch order and behavior.

## Known gaps / follow-ups
- Request handling is synchronous and single-threaded: `$/cancelRequest` is accepted as a notification, but an in-flight request cannot be preempted mid-computation. Adding async dispatch with cooperative cancellation is future work.
- `workspace/symbol`, `incomingCalls`, and cross-file rename scan workspace `.rbl`/`.rb`/`.redblue` files synchronously per request rather than caching an incremental index; bounded by `MAX_WORKSPACE_FILES` / `MAX_WORKSPACE_FILE_BYTES` / `MAX_WORKSPACE_TOTAL_BYTES` / `MAX_WORKSPACE_SYMBOLS`.
- Signature help covers user-declared functions in the current document; builtin arity signatures are not yet displayed.
