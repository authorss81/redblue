# Phase 197 — Cross-Compilation Target CLI Interface (`rb build --target`)

## Reproduction (before the change)

```
$ ./target/debug/rb build --target wasm32 examples/hello.rb
Redblue v0.25.0 - A programming language as readable as plain English
... usage text ...
$ echo $?
1
```

`build` was not a CLI subcommand. The name fell through to the generic usage
arm, so `rb build --target <triple>` could neither validate a target nor emit a
target-tagged artifact, even though `docs/FUTURE_ROADMAP_AND_DEFERRED.md:871-875`
lists the command.

## What changed

| File | Lines | What |
|---|---|---|
| src/build.rs | +1112 (new) | New build module: `--target`/`-o`/`--output` parsing with conflict and missing-value refusal (including dash-leading `-o`/`--output` values), `--` terminator handling, target resolution (`bytecode`, the current host triple and its `host`/`native`/`linux-x64`… aliases, `wasm32`/`wasm32-wasi`/`wasm32-wasip1`/`wasm32-unknown-unknown` and foreign host triples refused with a reason), compile plus bytecode round-trip verification, deterministic FNV-1a metadata with the source root, raw `.rbc` output for `bytecode`, a `RBLDEXE1` self-extracting native executable for the host triple (this `rb` image with the compiled program appended), default `.rbc`/`.rba` output paths, in-memory artifact verification, atomic temporary-file write plus rename with execute-bit-only permission widening, and `run_embedded_program` using the recorded root so the built executable resolves imports from the source directory |
| src/lib.rs | +36 | Register `pub mod build`; run an appended program before any command dispatch; dispatch `rb build` for bare and flagged invocations before the positional arms; document `rb build` in `rb help`. Resumed merge: the new `build` arm and `main`'s newer `format` arm are both kept, side by side, in the flag-dispatch match |
| tests/build_target_test.rs | +875 (new) | 20 integration tests driving the real `rb` binary: target selection, aliases, refusals, metadata, artifact content, default extensions, built-executable success, built-executable runtime failure, built-executable import-root parity with `rb run`, and cleanup/no double `Error:` prefix after a failed rename |
| phases/phase-197/FINDINGS.md | +69 (new) | F-197-01: the missing Cranelift/WASI code generator, with reproduction and why it is out of scope |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | +6 | F-197-01 row under "Build & Cross-Compilation Backends", `[OPEN]`, targeted at the Phase 197 Cranelift/WASI follow-up |

### Review fixes (round 4)

| Finding | Fix |
|---|---|
| MAJOR: `source`, `target` and `format` were interpolated into the trailer metadata unescaped, so a source path containing a newline could inject a second `root:` line | `artifact_metadata` now escapes every interpolated field (`target`, `source`, `root`, `format`), and `edge_artifact_metadata_round_trips_a_source_with_control_characters` pins six metadata lines plus the real root |
| MINOR: the default target (`bytecode`) was silent | `rb build`'s missing-source error and the `rb help` line now state `default target: bytecode` and how to request a native executable; the integration test asserts both |
| MINOR: a matching `RBLDEXE1` magic with corrupt length fields fell through to CLI dispatch and exited 0 | `run_embedded_program` now reports `This Redblue executable carries metadata it cannot read` when the payload range is unreadable; `edge_rb_build_executable_with_a_corrupted_trailer_reports_an_error` runs a real corrupted artifact and asserts a non-zero exit with no CLI fallback |

The command has exactly two outputs, and both run:

- `bytecode` writes the ordinary `.rbc` encoding, run with `rb vm`.
- the current host triple writes `program.rba`: a copy of this `rb` binary with
  the program's bytecode appended behind an `RBLDEXE1` trailer, so
  `./program.rba` runs the program with no `rb` on `PATH`.

Every other target — `wasm32-*`, a foreign host triple, an unknown spelling — is
refused before the source is read, naming the target and what is supported. No
`.wasm` file, no foreign-triple binary and no inert container is written.

## Tests added

### Unit tests — `src/build.rs` (22 `#[test]`)

| Test | Edge class covered |
|---|---|
| resolve_target_accepts_the_host_and_every_alias_for_it | singleton: `host`, `native`, `linux-x64`, `linux-x86_64` and mixed case all resolve to the host triple |
| resolve_target_maps_every_platform_alias_to_its_canonical_triple | duplicate/malformed: every platform alias names its canonical triple in the refusal |
| edge_resolve_target_produces_the_aliased_target_when_it_is_the_host | boundary: an alias for the *current* host is accepted, not refused |
| edge_resolve_target_is_case_insensitive_for_canonical_triples | malformed input: upper-case triple is normalized; the raw spelling never leaks into the comparison |
| edge_resolve_target_refuses_wasm_and_names_the_missing_backend | failure: `wasm32`, `wasm32-wasi`, `WASM32-WASI`, `wasm32-wasip1` all refused, naming WebAssembly and the supported targets |
| edge_resolve_target_refuses_an_unknown_triple_listing_the_supported_targets | failure: `plan9-x86_64` refused with bytecode and the host triple listed |
| host_triples_puts_the_current_host_first_and_lists_every_known_triple | boundary: host first, every known triple present, no duplicates |
| parse_build_args_honours_the_option_terminator | malformed input: `--` makes `-dash.rb` a source; a source literally named `--target` |
| edge_parse_build_args_refuses_a_missing_or_empty_output_value | empty: `-o`, `--output`, `--output=`, `-o ""`, `-o --target` and `--output --target` all refused naming output |
| edge_parse_build_args_refuses_conflicting_and_repeated_flags | duplicate keys: repeated and mixed `-o`/`--output`, `--target`/`--target=` refused |
| edge_parse_build_args_refuses_a_second_positional | boundary: a second source file is refused by name |
| edge_parse_build_args_refuses_an_unknown_flag | malformed input: `--verbose` refused by name |
| edge_default_output_path_keeps_the_source_directory_and_its_own_extension | boundary: `.rb`, extensionless, `./`, dotted directory, dotted file name, `.hidden`, absolute path, and the `.rba` host extension |
| embedded_trailer_round_trips_and_keeps_the_executable_image | happy path: trailer round-trips and the executable image is preserved unchanged |
| edge_embedded_trailer_rejects_truncated_or_corrupted_tails | out of bounds: every truncation of the artifact yields no out-of-range range; a flipped magic byte and a `u32::MAX` metadata length are rejected |
| artifact_metadata_names_the_container_format_it_is_written_in | boundary: bytecode says `redblue-bytecode`, host says `native-executable`, never both |
| edge_artifact_metadata_marks_a_host_artifact_as_a_native_executable | type mismatch: target, format, byte length and zero digest all appear in the host metadata |
| edge_host_triple_names_the_c_library_this_binary_was_linked_against | boundary: on Linux the reported triple carries the env (`-gnu`/`-musl`) this binary was built for, Windows carries `-msvc`/`-gnu`, macOS carries `-apple-darwin`, and the host can always build for itself |
| edge_host_triple_for_names_every_platform_env_segment | boundary: every platform constant in `KNOWN_HOST_TRIPLES` has its env segment asserted (`gnu`, `musl`, `gnueabihf`, `msvc`, macOS) |
| edge_artifact_metadata_round_trips_a_root_with_control_characters | malformed input: a root containing newline, backslash and carriage return survives metadata escaping without splitting lines |
| edge_artifact_metadata_round_trips_a_source_with_control_characters | malformed input: a source path containing newline, backslash and carriage return round-trips, yields six metadata lines, and cannot inject a second `root:` line |
| edge_make_executable_adds_execute_bits_without_widening_the_mode | resource/state: `0o600` becomes `0o711` and `0o750` becomes `0o751` — building over a restrictive file never widens it to `0o755` |

### Integration tests — `tests/build_target_test.rs` (20 `#[test]`)

| Test | Edge class covered |
|---|---|
| rb_build_bytecode_target_emits_runnable_artifact_and_metadata | happy path: bytecode target emits decodable/runnable `.rbc` byte-identical to `compile_source`, plus metadata and digest |
| edge_rb_build_wasm32_aliases_are_refused_with_a_reason_and_no_artifact | failure: `wasm32`, `wasm32-wasi`, `WASM32-WASI`, `wasm32-wasip1` exit non-zero, name the missing WebAssembly backend, list what is supported and write no artifact |
| edge_rb_build_host_target_emits_a_runnable_native_executable | happy path: host triple emits an executable `RBLDEXE1` artifact that runs the program |
| edge_rb_build_host_aliases_emit_runnable_executables | boundary: `host` and `native` both emit a runnable executable tagged with the canonical triple |
| edge_rb_build_executable_reports_a_runtime_error | failure channel: a built executable whose program faults (`1 / 0`) exits non-zero, prints the runtime error on stderr, prints no result, and exits with the same status as `rb vm` |
| edge_rb_build_refuses_a_foreign_triple_instead_of_writing_an_inert_artifact | failure: a foreign triple is refused by canonical name, explains the missing backend and writes nothing |
| edge_rb_build_empty_and_unicode_sources_build_cleanly | empty/unicode: empty source builds an empty-program artifact; CJK/emoji/accented source round-trips |
| edge_rb_build_default_output_uses_the_target_extension | boundary: default output is `.rbc` for bytecode and `.rba` for the host |
| edge_rb_build_default_output_keeps_a_dotted_directory_and_dot_source | boundary: a dotted directory and `./prog2` keep their directory instead of collapsing |
| edge_rb_build_rejects_unsupported_target_with_valid_options | malformed input: an unknown triple is refused listing bytecode and the host triple; no artifact |
| edge_rb_build_missing_source_file_names_path_and_writes_nothing | resource: a missing source is refused by path and writes nothing |
| edge_rb_build_conflicting_output_flags_are_refused | duplicate keys: every `-o`/`--output` pairing and `-o` + `--output=` is refused without writing either path |
| edge_rb_build_missing_or_empty_target_and_source_are_refused | empty: missing `--target` value, empty `--target=` and a missing source all fail with a message; the missing-source message and `rb help` state the default target |
| edge_rb_build_missing_output_value_is_refused | empty: `-o`, `--output` and `--output=` without a path are refused |
| edge_rb_build_second_positional_is_refused_and_writes_nothing | boundary: a second positional, before or after the flags, is refused |
| edge_rb_build_option_terminator_allows_a_source_named_like_a_flag | malformed input: `-dash.rb` needs `--`; with it, it builds correctly |
| edge_rb_build_compile_error_writes_nothing_and_conflicting_target_flags_fail | failure: an unterminated string writes no artifact; two `--target` flags are refused |
| edge_rb_build_host_artifact_resolves_imports_from_the_source_directory | nesting/resource: a built artifact importing `MathUtils` runs from a different CWD and matches `rb run` because the trailer records the source root |
| edge_rb_build_post_write_failure_leaves_no_artifact_and_one_error_prefix | resource: a failed final rename leaves the existing path untouched, removes the temporary file, and prints exactly one `Error:` prefix |
| edge_rb_build_executable_with_a_corrupted_trailer_reports_an_error | failure: an artifact whose magic still matches but whose length fields are corrupt exits non-zero with the unreadable-metadata error instead of falling through to the CLI |

## Edge-case matrix

| Row | Status |
|---|---|
| empty | covered — empty source builds a valid empty-program artifact; empty/missing `--target` value, empty `--target=`, missing source and missing `-o` value are refused |
| singleton | covered — one source, one output flag and one target; `host`/`native` alias resolution |
| boundary | covered — default `.rbc`/`.rba` extensions, dotted directory/`./` output paths, first output flag accepted and second refused, first target accepted and second refused, execute-bit-only permission widening |
| out_of_bounds | covered for the artifact trailer — every truncation and a corrupted tail must never yield an out-of-bounds payload range. No indexed collection or numeric index surface is otherwise added |
| type_mismatch | N/A — CLI arguments are text; unsupported target strings, foreign triples and unknown flags are refused as malformed input |
| numeric_boundary | N/A — no numeric user input or arithmetic is added; the artifact digest is a fixed-width `u64` printed as 16 hex digits |
| unicode | covered — CJK/emoji/accented source compiles and its bytecode round-trips through the built artifact |
| nesting_recursion | covered for the trailer — a build strips any existing trailer first, so trailers never nest; target parsing is non-recursive |
| duplicate_missing_keys | covered — duplicate/conflicting `--target` and `-o`/`--output` flags, missing source, missing target value and empty target are refused |
| malformed_input | covered — unsupported target, foreign triple, `wasm32-*`, malformed source compile error, empty `--target=`, missing flag value and unknown flags |
| resource_limit | covered — missing source file, failed compile and refused target all return clean errors and leave no partial artifact; the built executable propagates a program fault as a non-zero exit with the runtime error on stderr |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 962 passed, 0 failed (includes the 22 `src/build.rs` unit tests) |
| cargo test --test build_target_test | 20 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-197" | pass — preflight clean (diff checks only; no build) |

Counts above were observed on the resumed tree after the merge-conflict
resolution below, on `redblue v0.34.0`.

`cargo test --all-targets` is run by the dispatcher's full gate immediately after
this report, not by the agent.

## Invariants touched

- None. `rb` remains the binary name, `.rb` the source extension, and the
  existing `rb compile`/`rb vm` bytecode format and language surface are
  unchanged.
- New CLI surface only: `rb build [--target <triple>] [-o <out>] <source.rb>`.
  `bytecode` target output is ordinary `.rbc` bytecode; host target output is a
  copy of the `rb` binary with the compiled program appended behind an
  `RBLDEXE1` trailer.
- `host_triple()` now reports the C library it was linked against
  (`-unknown-linux-musl` on a musl host, `-pc-windows-gnu` on a gnu Windows
  host), so a differently hosted `rb` neither misdescribes its artifacts nor
  refuses its own genuine triple.

## Known gaps / follow-ups

- No native or WebAssembly code generator exists: `rb build` cannot produce a
  foreign-triple binary or a `.wasm` module, and refuses both with a reason
  instead of writing an inert container. Recorded as F-197-01 in
  `phases/phase-197/FINDINGS.md` §1 and in
  `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md`, targeted at the Phase 197
  Cranelift/WASI follow-up.
- The host artifact is a self-extracting copy of this `rb` (bytecode plus the
  `rb` runtime), not a freestanding statically linked binary; it carries no
  symbol table, is not strippable to a smaller image, and is the size of `rb`
  plus the program.
- The built executable runs on this host only, because it *is* this host's `rb`
  image. Cross-host executables need the code generator above.
