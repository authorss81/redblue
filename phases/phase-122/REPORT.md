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

The four documentation blocks the finding names were recorded in
`tests/doc_blocks_known_fail.txt` with that exact error. `SPEC.md` § When also
had no `Not implemented` marker while the grammar treats `when` as an ordinary
identifier.

Decision: `then` stays **required** on `if`, `else if` and `unless`. No grammar
change. The documents are made to agree with the parser, the rule is stated in
prose, and § When is marked **Not implemented**, matching `async`.

## What changed

| File | Lines | What |
|---|---|---|
| SPEC.md | +33 −21 | adds `then` to every `if`/`unless` example that lacked it; states in prose that `then` is required on `if`, `else if` and `unless`; marks `§ When (Pattern Matching)` **Not implemented** |
| HANDOUT.md | +3 −2 | adds `then` to the `if name is "World"` and `if files.exists("config.txt")` examples, and makes the file example create the `data.txt` it reads so it is a self-contained program |
| docs/GRAMMAR.md | +1 −1 | adds `then` to the `If Statement` example, so the defining grammar document no longer teaches the invalid spelling |
| tests/doc_blocks_test.rs | +827 −3 | the phase tests below; the resumed run added three `when`-behaviour tests, three tests pinning the moved control-flow examples, and three tests pinning the moved `break`, `files` and `unless` blocks, plus the four resumed-tree tests listed under "Tests added" |
| tests/doc_blocks_runs.txt | +47 −42 | the four missing-`then` blocks are gone; `SPEC.md:627`, `SPEC.md:1109`, `HANDOUT.md:42`, `HANDOUT.md:140` and the zip/tar block (`SPEC.md:1696`) are RUNS; every key after an inserted line is re-anchored |
| tests/doc_blocks_fragments.txt | +18 −21 | the `when` block (`SPEC.md:457`) stays a FRAGMENT with an updated reason; the `break` and `files` blocks moved out to KNOWN-FAIL; every SPEC key after the inserted prose is re-anchored at `+12` |
| tests/doc_blocks_known_fail.txt | +9 −11 | the four `Expected 'then'` entries are gone; `SPEC.md:591` (`break`) and `SPEC.md:1529` (`files`) join it with their real errors; `HANDOUT.md:140` moved to RUNS because it now creates its own input |
| docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md | +1 row | records `F-122-01`, the stale roadmap citation repaired only so the full suite can run |
| phases/phase-122/FINDINGS.md | new | the executable reproduction for `F-122-01` |
| tests/unreviewed_work_ack_test.rs | +4 −1 | drops the SHA pin for `ee9f298`, phase-122's delivery commit: while 122 is the phase under review the subject rule acknowledges it, and the delivery-rule test refuses a SHA that overlaps it |

### Merge-conflict resolution (resumed tree)

The parked attempt was merged onto newer `main`, which had already landed the
same phase as `97c916c` plus the `HANDOUT.md` change that makes the file
example write `data.txt`. Conflicts in `tests/doc_blocks_test.rs`,
`tests/doc_blocks_runs.txt`, `tests/doc_blocks_known_fail.txt` and this report
were resolved in favour of `main`'s newer classification: the parked attempt
still expected `HANDOUT.md:140` to be a KNOWN-FAIL on the missing input, but
`main` had already made that block self-contained and RUNS. Keeping the stale
KNOWN-FAIL row (and the parked `edge_handout_files_example_is_a_known_failure`
test) would have made the suite fail against the current document. Every SPEC
key from `main` survives, and the four phase tests added by this resumed run
are below; the only entry not carried over is the stale `HANDOUT.md:140`
KNOWN-FAIL row, which no longer describes the block.

`tests/unreviewed_work_ack_test.rs` also conflicted semantically with
`RBOPS_PHASE=phase-122`: `536ef7f` had pinned the delivery commit `ee9f298` by
SHA on the assumption that phase-122 had left review, but this re-dispatch puts
it back under review, where the subject rule already acknowledges it. The SHA
pin is removed for this run; the sanctioned next-phase handoff re-pins it once
122 is no longer under review.

### Resumed-run correction

The preserved work re-anchored the SPEC block keys by `+9` lines, but the prose
paragraph inserted before § When adds `+12`. Every SPEC key at or after the
insertion therefore pointed at a line that is not a block, which is why
`doc_blocks_test` failed on the resumed tree. This run re-anchored all of them at
the correct `+12` offset; no classification changed except the intended moves.

Every moved entry, with its final location:

| Old key | New key | Moved to | Why |
|---|---|---|---|
| `SPEC.md:615` | `SPEC.md:627` | RUNS | `to add` / `to max` now carry `then`; `rb run` and `rb compile` both exit 0 |
| `SPEC.md:1097` | `SPEC.md:1109` | RUNS | `if config is nothing then`; exits 0 |
| `HANDOUT.md:42` | `HANDOUT.md:42` | RUNS | `if name is "World" then`; exits 0 |
| `HANDOUT.md:140` | `HANDOUT.md:140` | RUNS | now carries `then` and writes the `data.txt` it reads, so it is a self-contained program; `rb run` and `rb compile` both exit 0 |
| `SPEC.md:579` (fragment) | `SPEC.md:591` | KNOWN-FAIL | a bare `break` compiles and fails with `RuntimeError: 'break' is only valid inside a loop` |
| `SPEC.md:1517` (fragment) | `SPEC.md:1529` | KNOWN-FAIL | a whole program that compiles and fails with `IoError` on the missing `data.rb` |
| `SPEC.md:1684` (fragment) | `SPEC.md:1696` | RUNS | the zip/tar block creates the archives it reads; `rb run` and `rb compile` both exit 0 |
| `SPEC.md:445` | `SPEC.md:457` | FRAGMENT | § When's unimplemented form; reason now names the missing feature and `when` |

### Out-of-scope gate repair

`F-122-01`: unrelated roadmap commits shifted the performance table in
`docs/FUTURE_ROADMAP_AND_DEFERRED.md`, so the citations in `NATIVE.md` and
`src/bytecode/format.rs` named lines that no longer hold the symbols the test
expects. This pre-existing failure predates the phase. Only the two-line
coordinate correction is applied so the full suite can run; it is recorded in
`docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` and `phases/phase-122/FINDINGS.md`.

## Tests added

| Test | Edge class covered |
|---|---|
| `edge_no_documentation_block_is_recorded_as_failing_on_missing_then` | malformed input / documentation drift: no KNOWN-FAIL row may record `Expected 'then'`; a synthetic offending row proves the matcher has teeth |
| `edge_missing_then_is_a_parser_error_not_silently_accepted` | malformed input / failure channel: a bare `if` and a bare `unless` must return `Err` containing `Expected 'then'` |
| `spec_states_that_then_is_required_after_if_and_unless` | missing prose: SPEC.md must state the rule in words |
| `edge_spec_when_section_is_marked_not_implemented` | missing marker: the `when` section must say `Not implemented` and explain that `when` is an ordinary identifier |
| `edge_every_conditional_header_in_documents_carries_then` | malformed input: scans every `if`/`else if`/`unless` header in SPEC.md, HANDOUT.md and docs/GRAMMAR.md blocks and counts them so it cannot pass vacuously |
| `edge_handout_files_example_is_self_contained_and_its_write_is_load_bearing` | resource limit / failure channel: the file example must be RUNS and both run and compile; deleting the write that creates `data.txt` must reproduce the `IoError`, so the write is load-bearing |
| `edge_spec_zip_and_tar_block_is_runs` | boundary / success: the zip/tar block must be RUNS and must both run and compile |
| `edge_then_is_required_after_else_if` | malformed input / failure channel: an `else if` without `then` must return `Err` containing `Expected 'then'`, while the same form with `then` runs |
| `edge_when_is_an_ordinary_identifier_and_its_form_does_not_parse` | malformed input / failure channel: `when` binds as an ordinary identifier, while the unimplemented pattern-matching form is a parser error |
| `edge_spec_when_block_is_a_fragment_because_the_form_is_unimplemented` | malformed input / classification: the `when` block must be a FRAGMENT whose reason says `not implemented` and names `when` |
| `edge_grammar_productions_require_then_and_mark_when_not_implemented` | malformed input / grammar drift: `if_statement` and `unless_statement` must require `'then'`, and the `when_statement` production must stay marked `NOT IMPLEMENTED` |
| `edge_spec_function_return_example_is_runs` | boundary / success: the moved `to max(a, b)` block must stay RUNS and must both run and compile |
| `edge_spec_might_fail_example_is_runs` | resource limit / success: the moved `might fail` block must stay RUNS and run despite the missing file |
| `edge_handout_conditional_example_is_runs_and_its_then_is_load_bearing` | malformed input / failure channel: the moved HANDOUT conditional must stay RUNS, and deleting its `then` must reproduce the parser error |
| `edge_spec_break_example_is_a_known_failure` | failure channel / loop-control: a bare `break` must be KNOWN-FAIL with the documented `RuntimeError`, and `run_source` must return `Err` |
| `edge_spec_files_example_is_a_known_failure_on_the_missing_input` | resource limit / failure channel: the `files` block must be KNOWN-FAIL with an `IoError` on the missing `data.rb` |
| `edge_spec_unless_example_is_a_fragment_with_unbound_name` | malformed input / classification: the `unless` block must stay a FRAGMENT naming the unbound `is_valid`, and `rb compile` must refuse it |
| `edge_legacy_missing_then_known_fail_keys_are_gone` | malformed input / documentation drift: the four keys the finding named may no longer record `Expected 'then'`, and no KNOWN-FAIL row may |
| `edge_missing_then_error_names_the_offending_token_and_line` | malformed input / failure channel: a bare `if` is a `Parser` error naming the found token `say` and the body line 2, not a panic |
| `edge_then_is_required_for_nested_if_inside_loop` | nesting: an `if` nested in `for each` must still require `then`, and the same form with `then` sums to 5 |
| `edge_then_is_required_after_a_unicode_condition` | unicode: a non-ASCII condition is rejected without `then` and accepted with it |

Edge-case matrix: empty, singleton, out-of-bounds, type mismatch, numeric
boundary and duplicate keys are **N/A** — this phase changes documentation
classification and adds no runtime code path. The applicable rows are malformed
input (missing `then`, unimplemented `when` form), missing documentation text,
the missing-input resource case, unicode (non-ASCII condition) and nesting (an
`if` inside a loop), all covered above.

## Gates

| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --all-targets` | 3331 passed, 0 failed |
| `../rbops/verify.sh phase-122` | pass |

## Invariants touched

- None in the language. The grammar still requires `then`; no keyword, `Value`
  variant, error type or `.rb` extension changed. The HANDOUT file example now
  writes the `data.txt` it reads, so the documentation block is self-contained.

## Known gaps / follow-ups

- Pre-existing KNOWN-FAIL blocks unrelated to `then` remain (e.g.
  `SPEC.md:688` `Expected 'end' but got Eof`, `SPEC.md:1147` call-depth guard).
  They are outside this phase's single concern and stay recorded.
- `PHILOSOPHY.md` still contains `if` spellings without `then`, but those
  blocks are explicitly illustrative pseudo-code whose reasons name a different
  construct; they are left for a future documentation phase.
- `F-122-01` (stale roadmap citations in `NATIVE.md` and
  `src/bytecode/format.rs`) is repaired here only to unblock the suite and is
  recorded for the owner phase to verify.
