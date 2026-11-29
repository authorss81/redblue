# Phase 122 — Make SPEC.md's control-flow examples parse: `then`, and the `when` marker

## Finding re-verification

The finding reproduces on `main`:

```bash
$ printf 'if x > 0\n    say "positive"\nend\n' > target/tmp/repro.rb
$ ./target/debug/rb run target/tmp/repro.rb
Error: ParserError: Expected 'then' but got 'say'
  --> target/tmp/repro.rb:2:5
exit=1
```

Four documentation blocks were recorded in `tests/doc_blocks_known_fail.txt`
with that exact error. `SPEC.md` § When also had no `Not implemented` marker
while the grammar already treats `when` as an ordinary identifier.

Decision: `then` stays **required** on `if`, `else if` and `unless`. No grammar change.
The documents are made to agree with the parser, and the rule is stated in
prose. `§ When` is kept and marked `Not implemented`, matching `async`.

## What changed

| File | Lines | What |
|---|---|---|
| SPEC.md | +30 −21 | adds `then` to every `if`/`unless` example that lacked it; states in prose that `then` is required on `if`, `else if` and `unless` headers; marks `§ When (Pattern Matching)` **Not implemented** |
| HANDOUT.md | +2 −2 | adds `then` to the `if name is "World"` and `if files.exists("config.txt")` examples |
| docs/GRAMMAR.md | +1 −1 | adds `then` to the `If Statement` example, so the defining grammar document no longer teaches the invalid spelling |
| tests/doc_blocks_test.rs | +498 −3 | the phase tests below, plus a repaired format string whose missing `{}` made the file fail to compile; the resumed run added three `when`-behaviour tests (+104) so § When's prose and bucket are backed by the parser and the grammar document, and three tests pinning the moved control-flow examples (+108) |
| tests/doc_blocks_runs.txt | +44 −41 | `SPEC.md:624`, `SPEC.md:1106`, `HANDOUT.md:42` moved from KNOWN-FAIL to RUNS; `SPEC.md:1693` (zip/tar) classified RUNS; all keys renumbered after the document edits |
| tests/doc_blocks_fragments.txt | +24 −21 | entries renumbered after the edits; no entry excuses a block on a missing `then`; `SPEC.md:1526` moved out because it compiles and fails only at runtime |
| tests/doc_blocks_known_fail.txt | +7 −10 | the four `Expected 'then'` entries are gone; `HANDOUT.md:140` is recorded honestly as a whole program that fails on its missing input file, not as a fragment; `SPEC.md:1526` joins it with its real `IoError` |

### Out-of-scope gate repair

A pre-existing citation drift in `NATIVE.md` and `src/bytecode/format.rs` — two
stale `docs/FUTURE_ROADMAP_AND_DEFERRED.md` line numbers left by a roadmap
renumbering (`:119`→`:139`, `:122`→`:142`) — made
`native_study_records_a_recommendation_and_the_components_it_cites` fail before
this phase changed anything. The minimal coordinate correction is applied here
only so the full suite can run, and it is recorded as `F-122-01` in
`docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` for the owner phase to verify. It is not
part of this phase's concern.

Every moved entry, with its new location:

| Old key | New key | Moved to | Why |
|---|---|---|---|
| `SPEC.md:615` | `SPEC.md:624` | RUNS | `to add` / `to max` now carry `then`; `rb run` and `rb compile` both exit 0 |
| `SPEC.md:1097` | `SPEC.md:1106` | RUNS | `if config is nothing then`; exits 0 |
| `HANDOUT.md:42` | `HANDOUT.md:42` | RUNS | `if name is "World" then`; exits 0 |
| `HANDOUT.md:140` | `HANDOUT.md:140` | KNOWN-FAIL | now carries `then`; it is a whole program that compiles and fails at runtime because `data.txt` is never created, so it is not a fragment |
| — | `SPEC.md:1693` | RUNS | zip/tar block creates the archives it reads; `rb run` and `rb compile` both exit 0 |

## Tests added

| Test | Edge class covered |
|---|---|
| `edge_no_documentation_block_is_recorded_as_failing_on_missing_then` | malformed input / documentation drift: no KNOWN-FAIL row may record `Expected 'then'`; a synthetic offending row proves the matcher has teeth |
| `edge_missing_then_is_a_parser_error_not_silently_accepted` | malformed input / failure channel: a bare `if` and a bare `unless` must return `Err` containing `Expected 'then'` |
| `spec_states_that_then_is_required_after_if_and_unless` | missing prose: SPEC.md must state the rule in words |
| `edge_spec_when_section_is_marked_not_implemented` | missing marker: the `when` section must say `Not implemented` and explain that `when` is an ordinary identifier |
| `edge_every_conditional_header_in_documents_carries_then` | malformed input: scans every `if`/`else if`/`unless` header in SPEC.md, HANDOUT.md and docs/GRAMMAR.md blocks and counts them so it cannot pass vacuously |
| `edge_handout_files_example_is_a_known_failure_on_the_missing_input` | resource limit / failure channel: the file example must run and fail with `IoError`, not the parser error, and be in KNOWN-FAIL |
| `edge_spec_zip_and_tar_block_is_runs` | boundary / success: the zip/tar block must be RUNS and must both run and compile |
| `edge_then_is_required_after_else_if` | malformed input / failure channel: an `else if` without `then` must return `Err` containing `Expected 'then'`, while the same form with `then` runs |
| `edge_when_is_an_ordinary_identifier_and_its_form_does_not_parse` | malformed input / failure channel (resumed run): `when` binds as an ordinary identifier, while the unimplemented pattern-matching form is a parser error |
| `edge_spec_when_block_is_a_fragment_because_the_form_is_unimplemented` | malformed input / classification (resumed run): the `when` block must be a FRAGMENT whose reason says `not implemented` and names `when` |
| `edge_grammar_productions_require_then_and_mark_when_not_implemented` | malformed input / grammar drift (resumed run): `if_statement` and `unless_statement` must require `'then'`, and the `when_statement` production must stay marked `NOT IMPLEMENTED` |
| `edge_spec_function_return_example_is_runs` | boundary / success (resumed run): the moved `to max(a, b)` block must stay RUNS and must both run and compile |
| `edge_spec_might_fail_example_is_runs` | resource limit / success (resumed run): the moved `might fail` block must stay RUNS and run despite the missing file |
| `edge_handout_conditional_example_is_runs_and_its_then_is_load_bearing` | malformed input / failure channel (resumed run): the moved HANDOUT conditional must stay RUNS, and deleting its `then` must reproduce the parser error |

Edge-case matrix: empty, singleton, out-of-bounds, type mismatch, numeric
boundary, unicode, nesting, duplicate keys are **N/A** — this phase changes
documentation classification and adds no runtime code path. The applicable rows
are malformed input (missing `then`, unimplemented `when` form), missing
documentation text, and the missing-input resource case, all covered above.

## Gates

| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --all-targets` | 3323 passed, 0 failed |
| `../rbops/verify.sh phase-122` | pass |

## Invariants touched

- None. The grammar still requires `then`; no keyword, `Value` variant, error
  type, `.rb` extension or example behaviour changed.

## Known gaps / follow-ups

- Pre-existing KNOWN-FAIL blocks unrelated to `then` remain (e.g.
  `SPEC.md:685` `Expected 'end' but got Eof`, `SPEC.md:1144` call-depth guard).
  They are outside this phase's single concern and stay recorded.
- `PHILOSOPHY.md` still contains `if` spellings without `then`, but those
  blocks are explicitly illustrative pseudo-code whose reasons name a different
  construct; they are left for a future documentation phase.
- The `NATIVE.md` citation drift above was not caused by this phase; it was a
  pre-existing suite failure found while running the resumed gates. It is fixed
  as a two-line coordinate correction, not a behaviour change, so the full
  suite could be green. No other stale citation was found in the same list.
