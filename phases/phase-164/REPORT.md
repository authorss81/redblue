# Phase 164 — Add Opt-In Gated `ffi` Dynamic Shared Library Bridge Skeleton

## Reproduced finding

`docs/FUTURE_ROADMAP_AND_DEFERRED.md:435-440` promises an `ffi.open` /
`ffi.symbol` / `ffi.call` bridge with strict C type marshalling. Before this
phase the language had no `ffi` name at all, and no capability flag could have
granted one:

```
$ printf 'say ffi.open("libm.so.6")\n' > target/tmp/ffi164/deny.rb
$ ./target/debug/rb run target/tmp/ffi164/deny.rb
Error: AnalyzerError: Unknown variable 'ffi'
  --> target/tmp/ffi164/deny.rb:1:5
1 | say ffi.open("libm.so.6")
  |     ^^^
exit=1
```

`rb run --allow-ffi` was likewise refused, because `capability::Sandbox::grant`
knew only `--allow-read`, `--allow-write`, `--allow-net` and `--allow-env`. The
finding reproduced on `main`; it was not stale.

## What changed

| File | Lines | What |
|---|---|---|
| src/ffi.rs | +1206 new | The bridge itself: `Primitive` (void, int, long, float, double, char*, void*, bool) and a strict `parse_signature` that refuses an empty signature, a missing `(` or `)`, trailing text, an empty parameter, an unknown type, a `void` parameter and more than 16 parameters (the bound is checked as each parameter is read, so a 1,000-parameter list stops at the seventeenth; refusal messages quote at most the first 64 bytes of a declaration, on a character boundary and with an ellipsis, so a long declaration produces a bounded message rather than an error text proportional to its input); a bounded process-wide handle registry (at most 1024 live handles, closed slots reused, tombstones preserving closed-handle refusal) with library/symbol/pointer kinds, an id and a deterministic per-process serial; a symbol records the library id and serial it was looked up in, so closing the library closes the symbol even when its slot is reused; `open` (refuses an empty path and a path that is not a regular file), `symbol` (refuses an empty name, a name over 256 bytes and anything that is not a C identifier), `call` (arity, per-argument type and range checks including the `int` range, the `long` 2^53 rule, the `f32` range for `float`, and registry validation of pointer handles for `void*`, then a clean refusal naming the missing native stage) and `close` (double close and use-after-close are refused); the registry checks id, serial, owning library and kind, and the registry's kind is the authority; refusal wording says what the registry actually checks — an id or token this process never issued, an edited token or kind — because the serial is a printed counter, not a secret, so a record rebuilt from a live handle validates; `close` validates a handle and tombstones it under one lock (re-checking liveness, token and kind at the tombstone), and `symbol` validates its library and registers the symbol under one lock, so a concurrent embedded invocation cannot recycle a slot between the check and the use. No `unsafe`, no address exposed. Nine unit tests. |
| src/capability.rs | +48 −3 | `Capability::Ffi` (`ffi`, `--allow-ffi`); `Sandbox` gains an `ffi` grant and `is_empty` counts it, so `--allow-ffi` engages the sandbox like any other flag; `Sandbox::check_ffi`; `Need::Ffi` plus the four `ffi_*` rows in `NEEDS`; and the free `check_ffi`, which is the one capability with **no compatibility mode** — with no sandbox installed it denies, because a native call is authority no program ever had. |
| src/runtime.rs | +51 | `ffi_open`, `ffi_symbol`, `ffi_call` and `ffi_close` dispatch arms, with `check_ffi` before argument extraction so a zero-argument denied call is still a `PermissionError`, and an arity refusal per call, at the one dispatch point both engines use. |
| src/stdlib.rs | +10 | `ffi` added to `MODULES` and `MODULE_MEMBERS` (`open`, `symbol`, `call`, `close`); the four names added to `MODULE_ONLY_BUILTINS`, deliberately not to the flat registry — a native call is not a name to offer beside `files.read`. |
| src/lib.rs | +6 −4 | `pub mod ffi`; `--allow-ffi` accepted by `run_options` and reserved after the file, so a grant written in the wrong place is refused instead of handed to the program. |
| SPEC.md | +53 | `### ffi` in the Standard Library: the flag, the handle rules (including that a closed library closes its symbols, the serial the registry checks and that it is a printed counter rather than a secret, and the stated filesystem authority of `--allow-ffi`), the signature vocabulary (including the `f32` range for `float`, the 2^53 rule for `long` and the `yes`/`no` rule for `bool`) and the refusal rules, with a runnable block. |
| README.md | +13 | `### FFI` in the Standard Library, in the same catalogue style as its neighbours. |
| SURVEY.md | +8 −6 | Module count 25 → 26, an `ffi` row, and the reconciled dotted-member count (192 after merging main's inventory); the `module_has_member` and `regex_builtin` citations re-anchored to the lines they now occupy (`src/stdlib.rs:406`, `src/stdlib.rs:2329`). |
| tests/doc_blocks_runs.txt | +13 −12 | The new SPEC.md block is classified RUNS: it compiles and exits 0, because it catches the denial and says `ffi needs --allow-ffi`. Re-anchored against the merged SPEC.md so both main's blocks and the new `ffi` block carry their current line numbers. |
| tests/doc_blocks_fragments.txt | +2 −2 | SPEC.md citations re-anchored against the merged SPEC.md (the insertion plus main's own shifts). |
| tests/doc_blocks_known_fail.txt | +2 −2 | Same re-anchor. |
| tests/stdlib_module_names_test.rs | +16 | The `every_module_the_documents_name_answers_a_call` table gains the `ffi` row: a program that runs without `--allow-ffi`, catches the refusal and prints `denied`. |
| tests/stdlib_gap_survey_test.rs | +25 | Reconciles SURVEY.md's module and dotted-member counts with `stdlib::MODULES` and `stdlib::MODULE_MEMBERS` itself. |
| tests/ffi_test.rs | +1026 new | Thirty-eight tests driving the real `rb` binary (see below). |

## Tests added

| Test | Edge class covered |
|---|---|
| `ffi_without_allow_ffi_is_a_permission_error` | failure asserted: `PermissionError` naming `ffi.open` and `--allow-ffi` |
| `edge_allow_read_alone_does_not_grant_ffi` | type/authority mismatch: another capability is not this one |
| `edge_a_denied_ffi_call_is_catchable_and_does_not_abort` | failure is a catchable runtime error, not an abort |
| `allow_ffi_opens_and_closes_a_declared_library` | singleton happy path: open → kind → close |
| `edge_open_of_a_path_that_does_not_exist_is_refused_cleanly` | resource/state: missing file |
| `edge_open_of_an_empty_path_is_refused_cleanly` | empty |
| `edge_open_of_a_directory_path_is_refused_cleanly` | malformed input: an existing path that is not a regular file |
| `edge_a_closed_handle_cannot_be_used_again` | resource/state: use after close |
| `edge_a_symbol_whose_library_was_closed_is_refused` | resource/state: symbol whose owning library was closed, refused before the native-stage check |
| `edge_a_symbol_cannot_follow_its_library_into_a_reused_slot` | resource/state: symbol's library slot recycled by a new `ffi.open` |
| `edge_printing_a_handle_is_deterministic_across_runs` | determinism: printing a handle gives the same record on every run |
| `edge_closing_a_handle_twice_is_refused` | duplicate operation |
| `edge_a_mismatched_handle_kind_is_refused` | type mismatch: symbol handle where a library handle is wanted |
| `edge_a_forged_handle_record_is_refused` | malformed input: hand-written handle record |
| `edge_a_handle_whose_id_was_edited_is_refused` | malformed input: edited id |
| `edge_a_non_handle_argument_is_refused_by_type` | type mismatch: nothing, number, text, list |
| `edge_a_malformed_signature_is_refused_without_a_panic` | malformed input: ten bad signatures, incl. empty, unclosed, unknown type, `void` parameter, `char**` |
| `edge_an_argument_that_does_not_fit_the_signature_is_refused` | boundary: arity, fraction for `int`, `2147483648`, text for `char*`, wrong types |
| `edge_a_long_argument_is_accepted_at_two_to_the_fifty_third_and_refused_above_it` | numeric boundary: `9007199254740992` (2^53) reaches the native-stage refusal; `18014398509481984` (2^54), its negative and `9007199254740994` (2^53+2) are refused naming 2^53; `1.5` refused as not whole, text refused by type |
| `edge_a_bool_argument_accepts_only_yes_or_no` | boundary/type: `yes` and `no` reach the native-stage refusal; `1`, `"yes"` and `nothing` refused naming `yes/no` |
| `edge_text_carrying_a_nul_byte_is_refused_where_a_char_pointer_is_wanted` | malformed input/unicode: `\u0000` text refused naming NUL and `char*`, plain text reaches the native stage |
| `edge_a_handle_record_rebuilt_from_a_printed_one_still_validates` | duplicate/key: a record rebuilt from a live handle's own printed id and token names the same slot and validates (the serial is a counter, not a secret) |
| `edge_a_number_outside_the_f32_range_is_refused` | numeric boundary: `1e300` refused for `float` naming f32, `3.5` reaches the native-stage refusal |
| `edge_allow_ffi_with_a_scoped_read_still_opens_a_library_outside_it` | authority boundary: `--allow-ffi` opens outside a scoped `--allow-read`, which still denies `files.read` |
| `edge_a_valid_signature_names_the_unimplemented_native_stage` | the honest failure channel for a valid declaration |
| `edge_a_symbol_name_over_the_length_bound_is_refused` | boundary: 257 bytes exceeds the 256-byte symbol-name bound |
| `edge_a_symbol_name_that_is_not_an_identifier_is_refused` | malformed input: empty, space, leading digit, punctuation, NUL |
| `edge_allow_ffi_after_the_file_is_refused` | flag placement |
| `edge_allow_ffi_with_a_path_is_refused` | `--allow-ffi=<path>` is not a scoped grant |
| `edge_a_denied_ffi_call_with_no_arguments_is_still_a_permission_error` | capability refusal precedes arity for all four calls |
| `edge_a_forged_pointer_handle_is_refused_as_a_void_pointer_argument` | malformed input: hand-written pointer handle against registry |
| `edge_closing_a_forged_pointer_handle_is_refused` | malformed input: `ffi.close` of a pointer handle is refused by kind |
| `edge_a_library_handle_relabelled_pointer_is_refused_as_a_void_pointer` | malformed input: edited kind cannot become a pointer |
| `edge_nothing_is_accepted_as_a_null_void_pointer` | boundary: null `void*` reaches the native-stage refusal |
| `edge_the_handle_registry_refuses_past_its_bound` | resource limit: live handle registry bound |
| `edge_closing_a_handle_makes_room_for_another` | resource reuse: closed slots reclaimed |
| `edge_closing_a_library_reclaims_the_slots_of_its_symbols` | resource reuse: 2,000 open → symbol → close(library) cycles release both slots |
| `edge_closing_a_symbol_after_its_library_is_refused_as_closed` | duplicate operation: closing a symbol its library already closed is refused |
| `ffi::tests::edge_a_signature_parses_and_normalises_its_spelling` | singleton/boundary |
| `ffi::tests::edge_an_empty_signature_is_refused_with_a_shape_to_write` | empty |
| `ffi::tests::edge_a_signature_with_too_many_parameters_is_refused` | resource limit (16 parameters) |
| `ffi::tests::edge_a_thousand_parameter_signature_is_refused_at_the_bound` | resource limit: a 1,000-parameter signature stops at the seventeenth, not after materialising the list — the tail past the bound is spelled `bogus`, so a refusal raised after the list was read would name it; message under 512 bytes |
| `ffi::tests::edge_a_refusal_quotes_at_most_a_short_prefix_of_a_long_signature` | resource limit: 100,000-byte answer type and 100,000-byte parameter each produce a message under 512 bytes with an ellipsis |
| `ffi::tests::edge_the_quote_of_a_non_ascii_signature_stays_valid_text` | unicode: truncation lands on a character boundary |
| `ffi::tests::edge_a_void_parameter_is_refused` | type boundary |
| `ffi::tests::edge_an_identifier_rule_matches_c` | unicode and boundary: `naïve` is not an identifier |
| `ffi::tests::edge_the_handle_registry_is_bounded_and_reuses_closed_slots` | resource limit and reuse |

## Gates

| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass, 0 warnings |
| `cargo test --lib` | 864 passed, 0 failed |
| `cargo test --test ffi_test` | 38 passed, 0 failed |
| `cargo test --test capability_test` | 19 passed, 0 failed |
| `cargo test --test doc_blocks_test` | 30 passed, 0 failed |
| `cargo test --test stdlib_module_names_test` | 22 passed, 0 failed |
| `cargo test --test stdlib_module_docs_test` | 90 passed, 0 failed |
| `cargo test --test stdlib_gap_survey_test` | 6 passed, 0 failed |
| `cargo test --test stdlib_modules_test` | 136 passed, 0 failed |
| `cargo test --test method_map_test` | 47 passed, 0 failed |
| `cargo test --test module_system_test` | 14 passed, 0 failed |
| `cargo test --test keyword_reservation_test` | 47 passed, 0 failed |
| `cargo test --test tooling_grammar_test` | 185 passed, 0 failed |
| `cargo test --test formatter_test` | 77 passed, 0 failed |
| `cargo test --test random_builtin_test` | 43 passed, 0 failed |
| `cargo test --test might_fail_test` | 22 passed, 0 failed |
| `cargo test --test repl_module_completion_test` | 2 passed, 0 failed |
| `cargo test --test handout_claims_test` | 7 passed, 0 failed |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-164` | PREFLIGHT CLEAN (diff checks; no build run) |

`cargo test --all-targets` was **not** run locally: AGENTS.md §9 and the phase
instruction reserve the full 67-binary suite for `verify.sh`/CI, which runs
immediately after this report. The suites above are every target the change can
reach: the capability table, the module tables, both documents' code blocks, the
survey inventory and the REPL vocabulary.

## Test requirement matrix

| Row | Status |
|---|---|
| empty | covered — empty path, empty signature, empty symbol name |
| singleton | covered — one library handle, one symbol, one-parameter signature |
| boundary | covered — `int` range edge `2147483648`, `long` 2^53 edge, `float` range edge `1e300`, `bool` `yes`/`no` only, 16-parameter limit, 256-byte symbol limit |
| out_of_bounds | covered — a handle id the process never issued, an index past the registry, a number outside the `f32` range, a `long` above 2^53 |
| type_mismatch | covered — nothing/number/text/list where a handle is wanted; fraction where `int` or `long` is wanted; number where `char*` is wanted; number/text/nothing where `bool` is wanted; text where `long` is wanted |
| numeric_boundary | covered — `2147483648` for `int`, the 2^53 exactness rule for `long` (`9007199254740992` accepted, `18014398509481984`, its negative and `9007199254740994` refused naming 2^53), the `f32` range for `float` (with `3.5` passing), `1.5` for `int` and `long` |
| unicode | covered — `naïve` is refused as a symbol name (C identifiers are ASCII), NUL in a `char*` argument (via `\u0000`), and truncating a non-ASCII signature on a character boundary |
| nesting_recursion | N/A — no nested structure or recursion is introduced; a signature is a flat list of primitives bounded at 16 |
| duplicate_missing_keys | covered — a missing `id`/`token`/`kind` field in a hand-written handle record, a double `ffi.close`, a symbol whose owning library is closed or its slot reused, a symbol closed after its library already closed it, and a record rebuilt from a live handle's own printed id/token validating as that handle |
| malformed_input | covered — ten malformed signatures, non-identifier and over-length symbol names, a directory path for `ffi.open`, `ffi.close` of a pointer handle, `--allow-ffi=<path>`, `--allow-ffi` after the file |
| resource_limit | covered — the 16-parameter signature bound (enforced as each parameter is read, pinned with a 1,000-parameter signature whose unread tail is spelled `bogus`), refusal messages bounded under 512 bytes even for a 100,000-byte declaration, the 256-byte symbol-name bound, and the 1024 live-handle registry bound with slot reuse, including a library close releasing its symbols' slots over 2,000 cycles |

## Invariants touched

- `--allow-ffi` is a fifth capability flag. `rb run` with no capability flag is
  unchanged: read, write, network and environment keep their ambient authority,
  and `ffi` alone is denied without a flag.
- `MODULES` gains one module and `MODULE_MEMBERS` one row; the four names are
  module-only, so `BUILTIN_NAMES`, `stdlib::builtins()` and the flat completion
  surface are unchanged (`SURVEY.md` records the registry's 188 builtins after
  the merge with main, while the module-only names stay out of the flat table).
- No `Value` variant, `Error` variant, keyword, grammar rule or file extension
  changed.

## Known gaps / follow-ups

- **`ffi.call` does not marshal the native call.** The signature and every
  argument are validated, and then the call is refused with a `RuntimeError`
  naming the missing native stage. This is the skeleton the phase asks for, and
  it is deliberately not a shim: no Rust fast path answers in place of the
  native call, and no value is fabricated. `phases/phase-164/FINDINGS.md`
  records the next stage (dlopen/dlsym behind the same handle registry, with a
  per-platform `#[cfg]` and a real `.so` fixture).
- `ffi.open` checks that the path names a regular file but does not map it, so
  it does not yet report a missing symbol or an ABI mismatch.
- The handle registry is process-global and bounded at 1024 live handles;
  closed slots are reused (clearing their label/token strings) so a program that
  opens and closes handles in a loop does not grow it, and opening more than the
  bound is a clean `RuntimeError` naming `ffi.open`/`ffi.symbol` and the bound.
  A stale handle from a reused slot is refused by the token check.
