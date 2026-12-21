# Phase 199 — Implement Interactive Local Documentation Server (`rb doc --serve`)

## Reproduction

Before the change:

```
$ cargo run --bin rb -- doc --serve
Error reading file --serve: No such file or directory (os error 2)
exit=1
```

`rb doc --serve` fell into the `3`-argument arm as `rb doc <file>` with the
file named `--serve`. `src/doc.rs` only produced Markdown strings; there was no
HTTP server anywhere in `src/` (no `TcpListener` in the tree), so
`docs/FUTURE_ROADMAP_AND_DEFERRED.md` Phase 199's local doc server and
playground bridge export did not exist.

## What changed

| File | Lines | What |
|---|---|---|
| src/doc_server.rs | +1414 | new `DocServer`: binds `127.0.0.1:<port>` (0 = ephemeral), serves `/`, `/doc/<path>.html`, `/playground.json`, `/playground`, 404/405/400/408/414/500 responses, bounded line reader with a per-request deadline re-armed before every read, whole-request `DeadlineRead` socket deadline, percent decoding, named `IoError` for bad roots and unreadable directories/examples, canonical root containment and symlink skipping, polled non-blocking accept loop that records fatal listener failures for `shutdown()`/CLI reporting, per-connection request threads capped at `MAX_CONNECTIONS` (16) with a tested 503 refusal past the cap, idempotent `shutdown()` + `Drop` that does not wait for stalled requests, file/depth caps with the depth and file truncation marked in the index, `MAX_DOC_BYTES` per-file and `MAX_BRIDGE_BYTES` per-bridge read caps (named `IoError`/500 instead of an unbounded allocation), non-UTF-8 file names skipped so the index and the routes agree, `HEAD` body suppression on the 414 and read-error answers as well as the 200s, `Allow: GET, HEAD` on 405, 400/408 answers for unreadable request lines and timed-out reads, and unit tests for the line reader, the file cap, the unreadable directory and the body-less `HEAD` answers |
| src/lib.rs | +70 | `pub mod doc_server;`, `rb doc --serve [--root <dir>] [--port <n>]` arm + `doc_serve_args` parser before the `3` arm, CLI polls the accept loop failure instead of parking on a dead listener, `rb help` lists the server usage |
| tests/doc_server_test.rs | +1213 | 32 integration tests (library API and CLI binary), including HTML escaping, nested subdirectory routing, the file cap, the depth truncation marker, the 503 connection cap and its recovery, `failed_requests()` on a client that disconnects mid-response, the per-file byte cap and the bridge byte budget, `HEAD` on 414/400, non-UTF-8 file names, silent-connection concurrency, raw invalid-UTF-8 request lines, unreadable bridge examples, and playground asset hygiene |

## Tests added

`tests/doc_server_test.rs` (`cargo test --test doc_server_test`: 32 passed, 0 failed)
plus 8 unit tests in `src/doc_server.rs` (`cargo test --lib`: 894 passed, 0 failed):

| Test | Edge class covered |
|---|---|
| doc_server_serves_generated_html_and_shuts_down | happy path, ephemeral port, HTML 200, bridge JSON, shutdown closes listener |
| edge_doc_server_empty_root_index_is_empty | empty — empty directory index and empty bridge examples |
| edge_doc_server_file_root_is_refused | type mismatch / permission-adjacent — a file is not a doc root, named IoError |
| edge_doc_server_missing_root_is_a_named_io_error | missing key / resource — nonexistent root, named IoError with path |
| edge_doc_server_unknown_and_traversal_routes_are_404 | out_of_bounds — unknown route, missing doc, `..` and `.` traversal all 404 |
| edge_doc_server_rejects_non_get_requests | boundary — POST is 405 with `Allow: GET, HEAD` |
| edge_doc_server_malformed_source_is_a_500_page | malformed input — bad source is 500 page, server and index survive |
| edge_doc_server_serves_unicode_prose_and_filenames | unicode — non-ASCII filename percent-encoded/decoded, prose and charset preserved |
| edge_doc_server_serves_documented_file_in_subdirectory | nesting — `sub/mod.rb` is listed with its relative link and served at `/doc/sub/mod.rb.html` |
| edge_doc_server_head_requests_omit_the_body | boundary — HEAD has same status and Content-Length but no body |
| edge_doc_server_head_failures_omit_the_body | boundary — HEAD on a 414 overlong line and a 400 unreadable line carries no body |
| edge_doc_server_overlong_request_line_is_414 | out_of_bounds / resource — >8KB request line bounded and answered 414 |
| edge_doc_server_invalid_utf8_path_is_400 | malformed input — `%FF` path is 400 with a named error |
| edge_doc_server_invalid_utf8_request_line_is_400 | malformed input — raw non-UTF-8 byte in the request line is answered 400 instead of dropped |
| edge_doc_server_file_cap_truncates | resource cap — 513 files on disk yield a 512-entry index and a 512-example bridge, with the listing marked truncated |
| edge_doc_server_depth_limit_is_reported_in_the_index | resource cap — a 13-deep directory is past `MAX_DEPTH`, its file is not listed, and the index says the listing is truncated |
| edge_doc_server_oversize_document_is_a_500_not_an_unbounded_read | resource cap — a file past `MAX_DOC_BYTES` is a named 500 for both `/doc/...` and `/playground.json`, while a small file still serves |
| edge_doc_server_bridge_budget_is_bounded | resource cap — files each under `MAX_DOC_BYTES` that together exceed `MAX_BRIDGE_BYTES` are a named 500 bridge, while the index still answers |
| edge_doc_server_refuses_past_the_connection_cap_and_recovers | resource / concurrency — `MAX_CONNECTIONS` stalled clients make the next connection a 503, `failed_requests()` stays 0, `failure()` stays `None`, and a normal request succeeds once the slots are freed |
| edge_doc_server_counts_a_client_that_disconnects_mid_response | failure channel — a client that resets mid-response bumps `failed_requests()` without setting the fatal accept-loop `failure()` |
| edge_doc_server_skips_a_filename_that_is_not_utf8 | malformed input / consistency — a non-UTF-8 file name is not listed with U+FFFD and the lossy route is 404 |
| edge_doc_server_unreadable_example_is_a_500_bridge | failure channel — an example that cannot be read is a named 500 bridge error, not silently omitted |
| edge_doc_server_silent_connection_does_not_block_other_requests | resource / concurrency — a client that connects and sends nothing delays neither another request nor shutdown |
| edge_doc_server_playground_page_has_no_broken_assets | consistency — `/playground` and `/playground.json` reference only routes this server serves |
| edge_doc_server_symlinks_outside_root_are_404 | out_of_bounds / path containment — symlinked files and directories outside root are skipped and 404 |
| edge_doc_server_escapes_html_in_doc_comments | malformed/injection input — `<script>`, `&`, quotes and an unmatched backtick in `///` prose are escaped and never emitted raw |
| edge_read_line_capped_refuses_an_expired_request_deadline | resource limit — per-request deadline refused with `TimedOut` before filling the line |
| read_line_capped_accepts_a_line_before_the_deadline | boundary — a line within the deadline still reads normally |
| edge_read_line_capped_keeps_the_method_of_an_overlong_line | boundary — the retained prefix of a `TooLong` line still names its method, bounded by `MAX_LINE + 1` |
| edge_doc_files_stops_at_the_file_cap | resource cap — `doc_files` returns exactly `MAX_DOC_FILES` of 513 sorted files, keeping the first ones |
| edge_doc_files_reports_an_unreadable_directory | permission-class error channel — an unreadable directory is a named `IoError`, not a silently shorter index |
| edge_request_timeout_is_answered_with_a_408 | malformed/resource input — a timed-out read is answered 408, not dropped |
| edge_unreadable_request_line_is_answered_with_a_400 | malformed input — an unreadable request line is answered 400, not dropped |
| edge_answer_read_error_omits_the_body_for_a_head_request | boundary — the 408 and 400 answers carry headers only when the request was `HEAD` |
| edge_cli_doc_serve_missing_port_value_is_refused | numeric boundary — `--port` with no value refused |
| edge_cli_doc_serve_missing_root_value_is_refused | missing key — `--root` with no value refused |
| edge_cli_doc_serve_bad_port_is_refused | numeric boundary — non-numeric, overflow, and negative `--port` refused |
| edge_cli_doc_serve_missing_root_is_a_named_io_error | CLI reproduction — missing root exits 1 with `IoError` and path |
| edge_cli_doc_serve_unknown_flag_is_refused | boundary — unknown flag refused naming the flag |
| edge_cli_doc_serve_serves_and_stops | end-to-end CLI — `--port 0` prints its URL, serves 200, child kill stops it |

Edge-case matrix rows:

- **nesting_recursion** — directory nesting is walked with a depth bound
  (`MAX_DEPTH = 12`) and a file cap (`MAX_DOC_FILES = 512`). Both bounds are
  tested on both sides (`edge_doc_files_stops_at_the_file_cap`,
  `edge_doc_server_file_cap_truncates`,
  `edge_doc_server_depth_limit_is_reported_in_the_index`).
- **duplicate_missing_keys** — the server has no keyed collection; missing
  files and roots are covered under the missing-key rows above.
- **type mismatch** — a file where a root directory is required
  (`edge_doc_server_file_root_is_refused`), and an oversize/non-text file where
  a source is expected (`edge_doc_server_oversize_document_is_a_500_not_an_unbounded_read`,
  `edge_doc_server_unreadable_example_is_a_500_bridge`).
- **permission errors** — a genuine `EACCES` fixture cannot be asserted from
  this environment (the CI runner may execute as root, where permission bits are
  not enforced). The walk's error channel is instead exercised deterministically
  by a directory that cannot be read (`edge_doc_files_reports_an_unreadable_directory`),
  and the closest permissions-class failures (a root that is a regular file, a
  missing root) are tested as well.
- **unicode and escapes** — valid UTF-8 names are served
  (`edge_doc_server_serves_unicode_prose_and_filenames`); a name that is not
  UTF-8 is skipped so the index and routes agree
  (`edge_doc_server_skips_a_filename_that_is_not_utf8`).

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 894 passed, 0 failed |
| cargo test --test doc_test | 20 passed, 0 failed |
| cargo test --test doc_server_test | 32 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-199" | PREFLIGHT CLEAN |

`cargo test --all-targets` was not run locally per AGENTS.md section 9 (the
full suite runs in the gate).

## Invariants touched

- None of the language invariants. `doc::generate` is unchanged; `rb doc <file>`
  still prints the same Markdown. Only the new `doc --serve` subcommand and a
  new public module `redblue::doc_server` were added.

## Known gaps / follow-ups

- Requests are answered on a thread per connection, capped at `MAX_CONNECTIONS`
  (16); past the cap a connection is refused with 503 instead of queueing
  (`edge_doc_server_refuses_past_the_connection_cap_and_recovers`). Each request
  is bounded by a 5-second per-request deadline that is re-armed on the socket
  before every read, so a client that connects and sends nothing cannot hold its
  request thread past the deadline, and `shutdown()`/`Drop` do not wait for
  in-flight request threads. An in-flight request that fails after the response
  has started (a client that went away) is counted by
  `DocServer::failed_requests()` rather than reported as a fatal accept-loop
  failure (`edge_doc_server_counts_a_client_that_disconnects_mid_response`);
  the fatal accept-loop failure itself (`DocServer::failure()` returning
  `Some`) cannot be triggered without breaking the listener, so only its
  healthy `None` state is pinned.
- `/playground.json` reads every documented file into memory, so reads are
  bounded by `MAX_DOC_BYTES` (256 KiB) per file and `MAX_BRIDGE_BYTES` (2 MiB)
  per bridge; a file or bridge past those bounds is a named `IoError` (500),
  not an unbounded allocation. `/doc/<path>.html` applies the same per-file cap.
  This means a documentation root whose total source exceeds 2 MiB cannot
  export a bridge; streaming the bridge would be a follow-up.
- A file whose name is not valid UTF-8 cannot be addressed by a route (request
  paths decode to `String`), so it is skipped by the walk rather than listed
  with U+FFFD replacement characters; serving such names would need a
  byte-oriented route decoder.
- `/playground` is a read-only shell that lists the examples exported by
  `/playground.json`; it deliberately references no `/wasm/` asset because the
  WebAssembly build (`wasm/README.md`) is a separate artifact not present in a
  documentation root. Serving the wasm build from the doc server is a follow-up.
- Embedded Redblue execution inside the browser remains the existing `wasm/`
  target's responsibility; the bridge (`/playground.json`) exports the runtime
  name and example sources it consumes.
