# Phase 180 — Reconcile Documentation Promises, Parameter Orders & Stdlib Aliases

## What changed
| File | Lines | What |
|---|---|---|
| `SPEC.md` | Literals block and both Finally examples | `set person to record { … }` became `set person to { name: "Alice", age: 30 }` (the parser reads a record literal without the `record` prefix). The `finally` examples called the ghost members `files.open`/`files.close`; they now call `files.read`, which the language actually has. |
| `SPEC.md` | 1 line per Finally call | `files.close(file)` → `say "closing data.rb"` in the first block and `print "closing what was opened\n"` in the second, so neither names a member `files` does not hold and the cleanup is an observable side effect; `print` is used because `say` output is buffered and not flushed when an uncaught failure ends the program |
| `SPEC.md` | finally prose and failure example | The prose now states the conditional: `might fail` catches the failure and leaves `nothing` in `file`; if the read had succeeded, the region would continue, and the `finally` is owed in both cases. The second block uses `1 + "a"` so the failure really propagates, prints `closing what was opened` from `finally` before the failure is reported, and ends with `Error: RuntimeError: Cannot add non-numbers` |
| `docs/GRAMMAR.md` | 3 production lines | Kept `isnt` in `neq_op`, `&&` in `and_op`, and `||` in `or_op` with the `NOT IMPLEMENTED (partial)` notes on the line above each production, matching the conformance suite's refused-alternative contract (`tests/keyword_reservation_test.rs`) |
| `tests/doc_blocks_runs.txt` | +1 row, −2 moved rows, SPEC.md keys re-keyed | `SPEC.md:89` moved out of known-fail into runs; every `SPEC.md:<line>` key after the 3-line shrink shifted by −3; `SPEC.md:1145` moved to known-fail because its failure now propagates; conflict markers resolved keeping every entry from `main` and this branch |
| `tests/doc_blocks_fragments.txt` | 1 reason shortened, keys re-keyed | `SPEC.md:1129` reason no longer says `files.open`/`files.close` are illustrative names — they are gone; keys shifted by −3; conflict markers resolved keeping every entry from `main` and this branch |
| `tests/doc_blocks_known_fail.txt` | −1 row, +1 row, keys re-keyed | `SPEC.md:89 Error: AnalyzerError: Unknown variable 'record'` removed; `SPEC.md:1145 Error: RuntimeError: Cannot add non-numbers` recorded; keys shifted by −3; conflict markers resolved keeping every entry from `main` and this branch |
| `tests/stdlib_signature_docs_test.rs` | new file + targeted fixes in review round | Doc consistency guards: documented dotted calls must resolve to a stdlib member; every `MODULE_MEMBERS` entry must be written as a call in SPEC.md and README.md (read with the same `documented_stdlib_calls` scanner, whitespace before `(` included); documented parameter order is read out of the SPEC call spelling, its arguments are checked against the target/pattern order, and the extracted spelling and its result comment are executed in both directions; bad arguments are refused by name; partial grammar operators are marked on the line above the production, carried by the production, and refused; the repaired SPEC block is checked with a line-anchored key match; the SPEC.md:1145 `finally` block is executed with stdout and stderr on one file and its cleanup-then-error ordering is pinned |
| `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` | 4 status cells, 4 descriptions | F-122-01 and F-115-01 marked `[RESOLVED — phase-180]` after verification; F-115-02 and F-115-04 marked `[RESOLVED — phase-180]` after confirming the `isnt`/`&&`/`||` partial notes sit above their productions and pinning that contract, with the residual language-design choice left as a note rather than an open documentation defect |

## Reproduction (before the change)
`SPEC.md:112` was `set person to record {`. Extracting the `SPEC.md:89`
```redblue block and running it:

```
$ sed -n 90,115p SPEC.md > target/tmp/lit.rb && ./target/debug/rb run target/tmp/lit.rb
Error: AnalyzerError: Unknown variable 'record'
  --> target/tmp/lit.rb:23:15
23 | set person to record {
   |               ^^^^^^
```

The block was parked in `tests/doc_blocks_known_fail.txt:10`, so the doc harness
stayed green over a stale example. `files.open`/`files.close` were likewise
ghost members (`stdlib::module_has_member("files", "open") == false`) written as
calls in `SPEC.md:1116,1120,1132`.

## Tests added
| Test | Edge class covered |
|---|---|
| `edge_every_documented_dotted_call_names_a_reachable_stdlib_member` | malformed input / drift — every `module.member(` in SPEC/README/GRAMMAR must be in `MODULE_MEMBERS` and backed by a builtin |
| `edge_a_document_naming_a_ghost_member_is_rejected` | asserts a failure is produced — synthetic doc naming `files.open` is refused, naming `files.read` is accepted |
| `edge_a_receiver_that_is_not_a_stdlib_module_is_not_a_member_call` | type mismatch — `xs.map`/`numbers.map`/`c.add` are value calls, not stdlib member calls; `list.map`/`text.split` are read |
| `edge_every_stdlib_member_is_documented_in_spec_and_readme` | empty/completeness — all 199 `MODULE_MEMBERS` entries must appear as calls in both SPEC.md and README.md |
| `edge_a_document_missing_a_member_signature_is_rejected` | asserts a failure is produced — a document with no signatures reports all 199 members missing, naming `text.split(` |
| `edge_documented_parameter_order_is_target_then_pattern` | boundary/order — the SPEC call spelling and its result comment are parsed from SPEC.md, the first two arguments are checked as target then pattern, and the parsed spelling plus its mirror answer different results |
| `edge_documented_stdlib_calls_refuse_a_bad_argument_by_name` | type mismatch / failure channel — 8 documented calls with a wrong-type argument are `RuntimeError`s naming the function and never `Unknown function` |
| `edge_the_spec_literals_block_runs_and_is_not_a_known_failure` | repaired block — `SPEC.md:89` is in runs, not known-fail, the record literal is written without `record`, and the refusal catalogue keeps `record {` |
| `edge_grammar_partial_operators_are_marked_and_refused` | malformed input — `isnt`, `&&`, `||` are marked `NOT IMPLEMENTED` on the line immediately above their production in GRAMMAR.md, the note names the recommended spelling, the production carries the refused alternative its refused sample exercises, and the language refuses the spelling |
| `edge_spec_finally_cleanup_prints_before_the_uncaught_failure` | ordering / observable cleanup — executes the `SPEC.md:1145` block with stdout and stderr on one file and asserts `closing what was opened` is the first line, followed by `Error: RuntimeError: Cannot add non-numbers` |

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test` (fast suites) | 2098 passed, 0 failed |
| `cargo test --lib` | 928 passed, 0 failed, 0 ignored |
| `cargo test --test doc_blocks_test` | 30 passed, 0 failed |
| `cargo test --test doc_test` | 20 passed, 0 failed |
| `cargo test --test bytecode_docs_test` | 21 passed, 0 failed |
| `cargo test --test stdlib_module_docs_test` | 90 passed, 0 failed |
| `cargo test --test stdlib_signature_docs_test` | 10 passed, 0 failed |
| `cargo test --test keyword_reservation_test` | 50 passed, 0 failed |

## Edge-case matrix
- **empty** — covered: a document with no signatures is reported missing every member (`edge_a_document_missing_a_member_signature_is_rejected`).
- **singleton** — covered: `check_documented_members` on a one-call document returns 1 (`edge_a_document_naming_a_ghost_member_is_rejected`).
- **boundary** — covered: the 150-member and 300-call floors stop the scanner silently reading nothing.
- **out_of_bounds** — N/A: this phase changes documentation and tests, not indexing or slicing behaviour.
- **type_mismatch** — covered: non-list receiver to `list.map`, non-text arguments to text functions (`edge_documented_stdlib_calls_refuse_a_bad_argument_by_name`).
- **numeric_boundary** — N/A: no numeric semantics changed.
- **unicode** — N/A: the scanner only reads ASCII identifier bytes, and no text slicing changed; existing unicode tests are untouched.
- **nesting_recursion** — N/A: no recursion or nested data structure changed.
- **duplicate_missing_keys** — covered: missing member in a document, and duplicate signatures are read as calls; missing `record`-prefix spelling is pinned by the repaired block test.
- **malformed_input** — covered: ghost member names (`files.open`), partial grammar operators (`isnt`, `&&`, `||`), and a known-fail recording that is no longer true.
- **resource_limit** — N/A: no runtime resource limit changed.

## Invariants touched
- None. Language syntax, `Value`, `Error`, `.rb` extension, and semantics are unchanged; `SPEC.md` examples were brought in line with the existing language.

## Known gaps / follow-ups
- `F-115-02` (`isnt`) and `F-115-04` (`&&`/`||`) are `[RESOLVED — phase-180]` in the ledger: the notes mark them Not Implemented above their productions, the productions carry the refused alternatives the conformance suite pins, and the new test pins the notes, the refused alternatives, and the refusals. Adding the spellings to the language remains a language-design choice, not a documentation defect.
- The `finally` prose now states the conditional accurately: the first block's `might fail` catches the failure and leaves `nothing` in `file`; if the read had succeeded the region would continue, and the `finally` is owed in both cases. The second block is the failure that is not caught and uses `print` because `say` output is not flushed when an uncaught failure ends the program.
- Full `cargo test --all-targets` and the RBOPS gate are left to the dispatcher per the local execution speed discipline.
