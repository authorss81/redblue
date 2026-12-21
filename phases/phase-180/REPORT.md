# Phase 180 — Reconcile Documentation Promises, Parameter Orders & Stdlib Aliases

## What changed
| File | Lines | What |
|---|---|---|
| `SPEC.md` | Literals block and both Finally examples | `set person to record { … }` became `set person to { name: "Alice", age: 30 }` (the parser reads a record literal without the `record` prefix). The `finally` examples called the ghost members `files.open`/`files.close`; they now call `files.read`, which the language actually has. |
| `SPEC.md` | 1 line per Finally call | `files.close(file)` → `say "closing data.rb"` in the first block and `print "closing what was opened\n"` in the second, so neither names a member `files` does not hold and the cleanup is an observable side effect; `print` is used because `say` lines are buffered in `Vm::output` and `Vm::run` (`src/interpreter.rs:2007-2021`) emits them only when the run succeeds or `sys.exit` was requested, so an uncaught failure drops every earlier `say`, while `print` writes at the point it is reached (`src/interpreter.rs:2692-2705`); that dropped output is recorded as F-180-01 in `phases/phase-180/FINDINGS.md` and the out-of-scope ledger |
| `SPEC.md` | finally prose and failure example | The prose now states the conditional: `might fail` catches the failure and leaves `nothing` in `file`; if the read had succeeded, the region would continue, and the `finally` is owed in both cases. The second block uses `1 + "a"` so the failure really propagates, prints `closing what was opened` from `finally` before the failure is reported, and ends with `Error: RuntimeError: Cannot add non-numbers`. The cleanup sentence now says the cleanup reports what it was doing instead of claiming it closes a handle the language does not expose |
| `docs/GRAMMAR.md` | verified, unchanged (0 changed lines) | Not modified by this phase: the `NOT IMPLEMENTED (partial)` notes above `neq_op`/`and_op`/`or_op` and the kept `isnt`/`&&`/`||` alternatives were already present from phase-115. Phase 180 inspected them and pinned them with a conformance test, matching the suite's refused-alternative contract (`tests/keyword_reservation_test.rs`) |
| `tests/doc_blocks_runs.txt` | +1 row, −2 moved rows, SPEC.md keys re-keyed | `SPEC.md:89` moved out of known-fail into runs; every `SPEC.md:<line>` key after the 3-line shrink shifted by −3; `SPEC.md:1145` moved to known-fail because its failure now propagates; conflict markers resolved keeping every entry from `main` and this branch |
| `tests/doc_blocks_fragments.txt` | 1 reason shortened, keys re-keyed | `SPEC.md:1129` reason no longer says `files.open`/`files.close` are illustrative names — they are gone; keys shifted by −3; conflict markers resolved keeping every entry from `main` and this branch |
| `tests/doc_blocks_known_fail.txt` | −1 row, +1 row, keys re-keyed | `SPEC.md:89 Error: AnalyzerError: Unknown variable 'record'` removed; `SPEC.md:1145 Error: RuntimeError: Cannot add non-numbers` recorded; keys shifted by −3; conflict markers resolved keeping every entry from `main` and this branch |
| `tests/stdlib_signature_docs_test.rs` | new file + targeted fixes in review round | Doc consistency guards: documented dotted calls must resolve to a stdlib member; every `MODULE_MEMBERS` entry must be written as a call in SPEC.md and README.md (read with the same `documented_stdlib_calls` scanner, whitespace before `(` included); a receiver must begin a whole identifier run, so a non-ASCII name ending in `files` (`caféfiles`) is not split into a stdlib call; documented parameter order is read out of the SPEC call spelling, its arguments are checked against the target/pattern order, and the extracted spelling and its result comment are executed in both directions; bad arguments are refused by name; partial grammar operators are marked on the line above the production, carried by the production, and refused; the repaired SPEC block is checked with a line-anchored key match; the SPEC.md:1145 `finally` block is executed with stdout and stderr on one file and its cleanup-then-error ordering is pinned |
| `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md` | 4 status cells, 4 descriptions, 2 new rows | F-122-01 and F-115-01 marked `[RESOLVED — phase-180]` after verification; F-115-02 and F-115-04 marked `[RESOLVED — phase-180]` after confirming the `isnt`/`&&`/`||` partial notes sit above their productions and pinning that contract, with the residual language-design choice left as a note rather than an open documentation defect; their `docs/GRAMMAR.md` defect locations now cite `132-133` and `140-143` (the note and production lines) rather than the stale `126-127`/`134-137`; F-180-01 records the dropped buffered `say` output on an uncaught failure (`[OPEN]`, next core phase) and F-180-02 records the phase-178 rebuilt-delivery acknowledgement repair and its dependency on the annotated `archive/phase-178-delivery` tag |
| `tests/unreviewed_work_ack_test.rs` | 1 acknowledgement entry + 1 `RebuiltDelivery` entry | Re-pointed the phase-178 delivery acknowledgement from the rebuilt-off SHA `d7d52ba…` (no longer in HEAD's history) to the delivery commit on HEAD `163c9a7…`, with the rebuild sentence naming `fd8feae`, and added the matching `REBUILT_DELIVERIES` entry so `edge_a_rebuilt_delivery_carries_exactly_the_delivery_it_replaced` verifies both commits carry the identical delta (+1932/-203, 6 files, +1212/-203 under `src/`) and that the rebuild diff equals the diff between their parents (the intervening `fd8feae` test/corpus fix); the replaced object is pinned by the annotated `archive/phase-178-delivery` tag on origin (pushed), `edge_a_rebuilt_delivery_carries_exactly_the_delivery_it_replaced` asserts the tag resolves to `d7d52ba`, and the shallow-clone history repair now fetches `+refs/tags/*:refs/tags/*` so a repaired clone obtains the tag without depending on a `rbops-wip/DELETE_*` branch; the stale entry is removed so the history audit is clean |
| `phases/phase-180/FINDINGS.md` | new file | Records the gate-repair rationale and evidence for re-pointing the phase-178 acknowledgement (`d7d52ba` is not an ancestor of `HEAD`, `163c9a7` is, both carry the same delta, and the annotated tag `archive/phase-178-delivery` pushed to origin retains `d7d52ba` so the test's `git cat-file -e` check holds on a fresh full clone), the tag dependency now noted in the acknowledgement entry, and the out-of-scope reproduction showing `say` lines buffered before an uncaught failure are dropped (F-180-01) |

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
| `edge_call_arguments_keep_nested_arguments_and_strip_leading_by` | nesting / boundary — nested list and record arguments keep their commas and quotes whole, and only an unquoted leading `by ` prefix is stripped |
| `edge_documented_call_handles_escaped_quotes_and_refuses_unterminated_strings` | malformed input / escapes — an escaped quote does not end the quoted argument scan, and an unterminated quoted argument returns `None` instead of a partial call |
| `edge_the_spec_literals_block_runs_and_is_not_a_known_failure` | repaired block — `SPEC.md:89` is in runs, not known-fail, the record literal is written without `record`, and the refusal catalogue keeps `record {` |
| `edge_grammar_partial_operators_are_marked_and_refused` | malformed input — `isnt`, `&&`, `||` are marked `NOT IMPLEMENTED` on the line immediately above their production in GRAMMAR.md, the note names the recommended spelling, the production carries the refused alternative its refused sample exercises, and the language refuses the spelling |
| `edge_spec_finally_cleanup_prints_before_the_uncaught_failure` | ordering / observable cleanup — executes the `SPEC.md:1145` block with stdout and stderr on one file and asserts `closing what was opened` is the first line, followed by `Error: RuntimeError: Cannot add non-numbers` |
| `edge_non_ascii_receiver_is_not_mistaken_for_a_stdlib_module` | unicode — non-ASCII receivers (`café.map`, `文件.read`) are not read as stdlib modules, an ASCII suffix of a non-ASCII name (`caféfiles.read`, `文件files.read`) is not split into `files`, and an ASCII `files.read` call beside them still is |
| `edge_whitespace_before_parenthesis_is_still_checked` | malformed input / failure channel — `files.open ("data.rb")` is still a call, `check_documented_members` returns `Err`, and the refusal names `files.open` |
| `edge_case_drift_in_a_member_name_is_refused` | malformed input / failure channel — `Files.read` is not a module, `files.READ` is a call and is refused by name |

## Gates
| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --lib --bins --test <every tests/*.rs except differential_test, bootstrap_selfhost_test, bootstrap_ship_test>` (the fast-suite selection `rbops/verify.sh` runs) | 4316 passed, 0 failed (the count `verify.sh` report-honesty measured from its fast-suite log) |
| `cargo test --lib` | 928 passed, 0 failed, 0 ignored |
| `cargo test --test unreviewed_work_ack_test` | 32 passed, 0 failed |
| `cargo test --test doc_blocks_test` | 30 passed, 0 failed |
| `cargo test --test doc_test` | 20 passed, 0 failed |
| `cargo test --test bytecode_docs_test` | 21 passed, 0 failed |
| `cargo test --test stdlib_module_docs_test` | 90 passed, 0 failed |
| `cargo test --test stdlib_signature_docs_test` | 15 passed, 0 failed |
| `cargo test --test keyword_reservation_test` | 50 passed, 0 failed |

## Edge-case matrix
- **empty** — covered: a document with no signatures is reported missing every member (`edge_a_document_missing_a_member_signature_is_rejected`).
- **singleton** — covered: `check_documented_members` on a one-call document returns 1 (`edge_a_document_naming_a_ghost_member_is_rejected`).
- **boundary** — covered: the 150-member and 300-call floors stop the scanner silently reading nothing.
- **out_of_bounds** — N/A: this phase changes documentation and tests, not indexing or slicing behaviour.
- **type_mismatch** — covered: non-list receiver to `list.map`, non-text arguments to text functions (`edge_documented_stdlib_calls_refuse_a_bad_argument_by_name`).
- **numeric_boundary** — N/A: no numeric semantics changed.
- **unicode** — N/A: the scanner only reads ASCII identifier bytes, and no text slicing changed; existing unicode tests are untouched.
- **nesting_recursion** — covered: nested list/record arguments and nested calls in `call_arguments` keep their commas and quotes whole (`edge_call_arguments_keep_nested_arguments_and_strip_leading_by`).
- **duplicate_missing_keys** — covered: missing member in a document, and duplicate signatures are read as calls; missing `record`-prefix spelling is pinned by the repaired block test.
- **malformed_input** — covered: ghost member names (`files.open`), partial grammar operators (`isnt`, `&&`, `||`), and a known-fail recording that is no longer true.
- **resource_limit** — N/A: no runtime resource limit changed.

## Invariants touched
- None. Language syntax, `Value`, `Error`, `.rb` extension, and semantics are unchanged; `SPEC.md` examples were brought in line with the existing language.

## Known gaps / follow-ups
- `F-115-02` (`isnt`) and `F-115-04` (`&&`/`||`) are `[RESOLVED — phase-180]` in the ledger: the notes mark them Not Implemented above their productions, the productions carry the refused alternatives the conformance suite pins, and the new test pins the notes, the refused alternatives, and the refusals. Adding the spellings to the language remains a language-design choice, not a documentation defect.
- The `finally` prose now states the conditional accurately: the first block's `might fail` catches the failure and leaves `nothing` in `file`; if the read had succeeded the region would continue, and the `finally` is owed in both cases. The second block is the failure that is not caught and uses `print` because `say` lines are buffered in `Vm::output` and `Vm::run` (`src/interpreter.rs:2007-2021`) emits them only on success or `sys.exit`, so an uncaught failure drops every earlier `say`; the dropped output is recorded as F-180-01 in `FINDINGS.md` and `docs/OUT_OF_SCOPE_FINDINGS_LEDGER.md`.
- Full `cargo test --all-targets` and the RBOPS gate are left to the dispatcher per the local execution speed discipline.
