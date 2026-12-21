# Phase 177 — Streaming Buffered File Reader & Lazy Line Iterators

## Reproduction
Before this phase, `files.open_lines` did not exist:

```
$ cat repro.rb
say files.open_lines("data.txt")
$ ./target/debug/rb run repro.rb
RuntimeError: Module 'files' has no function 'open_lines'
```

`files.lines` also read the whole file into one `String` before splitting it.
After the change a program can open a streaming reader, pull one line at a
time, and close it:

```redblue
set reader to files.open_lines("data.txt")
set line to files.next_line(reader)
say line
files.close(reader)
```

## What changed
| File | Lines | What |
|---|---|---|
| src/vfs.rs | +114 −4 | Shared `next_streamed_line` using `BufRead::read_until(b'\n')`, stripping `\n` and a preceding `\r` while preserving a lone `\r`; `read_lines` for `files.lines`; `LineReader`/`open_lines` on both the native filesystem and in-memory VFS. |
| src/stream.rs | +752 | Reader-handle registry: opaque record handles with `kind`, `id`, random serial, and `path`; `open_lines`/`next_line`/`close`; 64 open-reader bound; finished handles refused after close or eviction (most recent 1,024 remembered); ids never reused; thread-local table with `reset()` at program/session boundaries. |
| src/random.rs | +31 | Host randomness split by target: native `getrandom::fill`, wasm32 host import `redblue_host.random_fill`. |
| src/runtime.rs | +10 −6 | Dispatches `files_open_lines`, `files_next_line`, and `files_close`; `files.lines` calls `vfs::read_lines` rather than reading a whole file into memory. |
| src/stdlib.rs | +34 | Registers the three `files` members, flat builtin names, signatures, and effectful entries. |
| src/capability.rs | +8 | `files_open_lines` requires read authority; `files_next_line` and `files_close` are effectful with path authority checked at open. |
| src/interpreter.rs, src/bytecode/vm.rs | +14 | Program-boundary reader reset hooks; session constructors keep handles across REPL lines. |
| src/repl/mod.rs, src/repl/completer.rs, src/repl/editor.rs, src/repl/history.rs | ± | Session reset hooks and per-process/per-test scratch paths. |
| src/wasm.rs, src/upgrade.rs, build.rs, wasm/redblue.js, wasm/README.md, Cargo.toml, Cargo.lock | ± | wasm target support and host random-fill binding; target-gated dependencies. |
| SPEC.md, README.md | +18 | Document `files.open_lines`, `files.next_line`, and `files.close`. |
| tests/phase_177_streaming_files_test.rs | +759 | Integration coverage through both engines for mixed endings, empty files, multimegabyte streaming, invalid UTF-8, missing files, forged/closed handles, slot reuse, BOM/unicode, and path errors. |
| tests/stdlib_module_docs_test.rs | +39 | Answerable rows for the three new builtins. |
| SURVEY.md, tests/doc_blocks_*.txt | ± | Re-anchored inventory counts/member rows and documentation block line citations after merging onto current main. |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_streaming_matches_files_lines_on_mixed_line_endings | malformed/boundary — CRLF, LF, blank line, final line without newline matches `files.lines` |
| edge_streaming_empty_file_answers_no_lines | empty / out of bounds — empty file answers `nothing` repeatedly and closes cleanly |
| edge_streaming_reads_a_multimegabyte_file_line_by_line | boundary / resource — 2 MiB over 256 lines matches `files.lines` |
| edge_streaming_reports_invalid_utf8_at_the_offending_line | malformed / unicode — valid lines first, invalid UTF-8 line is a catchable `IoError` and closes handle |
| edge_open_lines_missing_file_is_a_catchable_io_error | resource / failure — missing file is catchable `IoError` naming path |
| edge_next_line_requires_a_live_reader_handle | type mismatch / stale handle — forged, non-record, missing and closed handles refused |
| edge_streaming_forgery_cannot_name_a_live_reader | boundary / stale handle — fabricated serial refused; copied live handle still reads |
| edge_leaked_readers_do_not_break_the_next_program | resource limit — 64 leaked readers released at program boundary |
| edge_streaming_walks_many_files_without_running_out_of_slots | resource limit — 100 sequential EOF walks without close never exhaust slots |
| edge_streaming_preserves_bom_and_unicode_exactly | unicode / malformed — BOM, emoji, CJK, RTL, combining marks, lone `\r` |
| edge_streaming_rejects_non_text_paths | type mismatch / malformed — non-text path and non-handle refused cleanly |
| edge_streaming_singleton_delimiters_and_one_very_long_line | singleton / boundary — one-line file and one long line |
| edge_open_lines_on_a_directory_is_a_catchable_io_failure | resource / failure — directory path is a catchable `IoError` |
| edge_streaming_first_line_invalid_utf8_is_a_catchable_failure | malformed / failure — invalid UTF-8 on the first line fails cleanly |
| edge_open_reader_follows_live_rewrites_appends_and_deletes_on_both_filesystems | resource/state — live rewrite, append, delete and recreate match across both filesystems |
| stream::tests::edge_the_reader_registry_is_bounded_and_never_reuses_an_id | resource / stale handle — registry bound, free slot, ids never reused, EOF frees slot |
| stream::tests::edge_the_finished_list_is_bounded | resource limit — finished handle list bounded |
| stream::tests::edge_a_reader_serial_is_not_derivable_from_its_id | boundary / forged handle — random serial differs from id |
| stream::tests::edge_the_oldest_finished_reader_is_forgotten_past_the_bound | resource limit — finished handle answers `nothing` until evicted, then closed |
| stream::tests::edge_open_at_the_bound_refuses_before_touching_the_file | resource / failure — 65th open refused before opening file, existing or missing |
| stream::tests::edge_reset_releases_every_reader_the_program_held | resource/state — reset releases all open readers |
| stream::tests::edge_a_handle_prints_as_a_debugging_record_with_its_random_serial | boundary — debug record shape includes stable kind/id/path and random 32-hex serial |

Edge-case matrix coverage:
- empty — covered (`edge_streaming_empty_file_answers_no_lines`, empty BOM/unicode cases)
- singleton — covered (`edge_streaming_singleton_delimiters_and_one_very_long_line`)
- boundary — covered (CRLF/LF/blank/no-final-newline, 2 MiB file, lone `\r`, random serial)
- out_of_bounds — covered (`nothing` at EOF, closed/forged handle refusal, slot bound)
- type_mismatch — covered (`edge_next_line_requires_a_live_reader_handle`, `edge_streaming_rejects_non_text_paths`)
- numeric_boundary — N/A: the reader surface takes paths and handles, not numeric inputs
- unicode — covered (`edge_streaming_preserves_bom_and_unicode_exactly`)
- nesting_recursion — N/A: no nested values or recursion introduced
- duplicate_missing_keys — covered (forged/missing handle fields refused as a live reader)
- malformed_input — covered (invalid UTF-8 first and later line, CRLF, BOM, directory path)
- resource_limit — covered (64-reader cap, 1,024 finished bound, 100 sequential walks, 2 MiB streaming)

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 921 passed, 0 failed |
| cargo test --test phase_177_streaming_files_test | 15 passed, 0 failed |
| cargo test --test doc_blocks_test | 30 passed, 0 failed |
| cargo test --test stdlib_gap_survey_test | 6 passed, 0 failed |
| cargo test --test stdlib_module_names_test | 24 passed, 0 failed |
| cargo test --test stdlib_module_docs_test | 90 passed, 0 failed |
| cargo test --test vfs_path_boundary_test | 9 passed, 0 failed |
| cargo test --test wasm_test | 64 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-177" | PASS (preflight clean; diff-based checks only, build skipped) |

## Resume note
Resolved the merge conflicts in `SURVEY.md` and the three
`tests/doc_blocks_*.txt` classification files by keeping main's newer modules,
builtins and documentation blocks while preserving phase-177's streaming reader
members, counts, and block classifications, re-anchored to the current tree.

## Invariants touched
- None. `.rb` extension, `to/if/for ... end`, `say`, `Value` variants, error
  variants, and existing language forms are unchanged; the change is additive
  under `files`.

## Known gaps / follow-ups
- None.
