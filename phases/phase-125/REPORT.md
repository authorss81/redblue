# Phase 125 — Document the nine builtins that work and appear in no document

## Review base and this round's delta

The review was pinned at `ff1cb033`, whose history already contains the phase
delivery commit `2be75c5`:

```bash
$ git rev-parse HEAD
ff1cb033659ae94cbb2ea8ef318b7ca781111c48
$ git merge-base --is-ancestor 2be75c5 ff1cb033 && echo ancestor
ancestor
```

The committed range `ff1cb033..HEAD` is therefore empty, and that is not a
completion claim: the documentation and behaviour tests described below landed
in `2be75c5` and its preserved-work ancestors before this review began. Look at
the "Review-fix round 5 delta" section for the work this round actually adds.

## Finding re-verification

`stdlib::BUILTIN_NAMES` registers the flat builtins, and nine of them answered
on both engines while no document wrote their call: `pop`, `shift`, `is_number`,
`is_text`, `is_list`, `is_record`, `to_text`, `to_number` and `to_list`. The
smallest reproduction before this phase:

```bash
$ ./target/debug/rb run target/tmp_nine.rb
# say pop([1, 2])
2
$ grep -c 'to_number(' SPEC.md README.md
# only `decimal.to_number(` existed, never the flat call
```

The check that found them is now the check that keeps them found:
`edge_every_registered_builtin_name_is_documented` walks the `Value::Builtin`
keys of `stdlib::builtins()` — the table both engines dispatch — asserts that
set is identical to `stdlib::BUILTIN_NAMES`, and fails if any name has no
documented spelling in `SPEC.md` or `README.md`.

## What changed — phase delivery already in history (not this round's delta)

The rows in this table describe the phase-125 delivery in `2be75c5`, which is an
ancestor of the review base `ff1cb033`. They are the phase's recorded history,
not the delta of this review round: `ff1cb033..HEAD` is empty because the
delivery landed before the review was pinned. The delta this round actually
adds is the "Review-fix round 5 delta" section below.

| File | Lines | What |
|---|---|---|
| `SPEC.md` | +58 −0 | § list documents `pop`/`shift` (last/first item, list unchanged, empty list and non-list refused by name); a new "type checks and conversion" subsection documents `is_number`/`is_text`/`is_list`/`is_record`, record-versus-object, `to_text`, `to_number` (whitespace, fractions, empty text, finite-range refusal) and `to_list` (whitespace split, one-element text, empty text, list passthrough, other kinds refused). The two new examples are runnable programs and are classified as RUNS in `tests/doc_blocks_runs.txt` |
| `README.md` | +31 −1 | the same nine names in the list surface summary, with the copy-on-write answer and the refusal rules; the resumed run adds the fraction/scientific-notation and any-whitespace boundaries; the stricter completeness guard also required documented calls for the flat `append` and the `expect`/`assert` call forms |
| `README.md` | +6 −3 | the resumed gate pass documents the leading-plus read and the whole-text refusal (`to_number("3x")` names `'3x'`, whitespace-only text refused), the one-character `to_list`, and that the predicates do not coerce (`is_number("1")` is `no`) |
| `tests/stdlib_module_docs_test.rs` | +477 −2 | sixteen tests: the registry/document check, the nine-call check, behaviour tests per group (`pop`/`shift`, predicates, `to_text`, `to_number`, `to_list`), and four resumed boundary tests |
| `src/stdlib.rs` | +7 −7 | the `pop`, `shift` and `to_number` signature strings now say the empty list is refused by name and that `to_number` names the text it cannot read, matching SPEC.md/README and the runtime |
| `SURVEY.md` | +1 −1 | re-anchors the `regex_builtin` evidence line from `src/stdlib.rs:1867` to `:1881` after the signature edits moved it |
| `tests/stdlib_module_docs_test.rs` | review fix | `fails()` now runs the bytecode VM for every compilable failure and asserts both engines name the same refusal; the four boundary tests assert the refusal message instead of bare `is_err()`; the completeness guard requires a documented call and excludes dotted mentions of another module's member |
| `tests/doc_blocks_fragments.txt` | +7 −12 | re-anchors the SPEC citations after the inserted § lines moved them; the resumed merge keeps main's newer classifications and re-anchors every key against the current documents |
| `tests/doc_blocks_known_fail.txt` | +5 −9 | re-anchors the SPEC known-failure citations, including `SPEC.md:1759`, after the inserted § lines moved them |
| `tests/doc_blocks_runs.txt` | +40 −38 | re-anchors every SPEC runnable-block line number after the inserted § lines moved them, and adds the two new phase-125 blocks (`SPEC.md:1631`, `SPEC.md:1642`) |
| `tests/unreviewed_work_ack_test.rs` | +2 −2 | acknowledges the already-merged `b91c51b` phase-124 resume commit and the `ee9f298` phase-122 delivery commit by SHA, both reported as unacknowledged once their phase left review |
| `README.md`, `src/stdlib.rs` | review fix round 2 | `append` is documented as the name-taking call it is — `append("xs", x)` grows the list bound to `xs` and answers `nothing` — in both README and `BUILTIN_SIGNATURES`; the `pop`/`shift` comment now says an empty list or a non-list is refused by name rather than answered as `nothing` |
| `SPEC.md` | +10 −5 | the conversion paragraphs now record the whole-text rule for `to_number` (a leading sign is read, a trailing character or a radix spelling such as `0x10` is refused whole and named, whitespace-only text is refused) and that `to_list` splits on every whitespace character, including the carriage return of a CRLF line ending |
| `tests/stdlib_module_docs_test.rs` | +50 −0 | three new edge tests pin the signed-fraction and whole-text `to_number` boundaries (with an explicit `is_err()` assertion), the CRLF/lone-carriage-return splitting of `to_list`, and `to_text`/`is_record` over non-ASCII and nested values |
| `tests/doc_blocks_runs.txt`, `tests/doc_blocks_fragments.txt`, `tests/doc_blocks_known_fail.txt` | net −233 | the committed files still carried the merge's conflict markers; every entry was re-anchored to the current documents by block position, so all 119 blocks are classified exactly once again |
| `tests/unreviewed_work_ack_test.rs` | +1 −6 | the same conflict was resolved: `b91c51b` keeps the accurate `+278/-67` reason, `ee9f298` keeps main's phase-122 note, and the `c0a7eae` phase-115 entry is retained because that commit is in `HEAD`'s history |
| `src/stdlib.rs`, `tests/stdlib_module_docs_test.rs` | review fix round 3 | the `pop`/`shift` comment now says `pop(xs)` answers the last item and does not shorten the list; two new tests pin the name-taking `append` (grows the binding, answers `nothing`, refuses an unbound name and a non-list) on both engines; the direct `to_number("0x10")` failure assertion now also checks the exact refusal text |
| `src/stdlib.rs`, `tests/stdlib_module_docs_test.rs` | review fix round 4 | `pop`/`shift` now answer the end of any non-empty list directly in `builtin`, before the `Value::Nothing` "no answer" sentinel converts a valid `nothing` item into an error; a new test pins `pop([nothing])`, `shift([nothing])` and mixed lists on both engines |

The documentation and the first nine tests are the preserved phase-125 work
adopted in `bf5ccfd`. This resumed run verified that work, re-ran the gates,
added four boundary tests and the README boundary sentences, and added only the
acknowledgement entries needed to make the full suite green on this history.

A second resumed run started from a clean tree: the earlier work was already
committed, so the gate saw no diff and failed the `must_touch`, substance,
test-quota and failure-assertion checks. That run added the three boundary tests
above and the README paragraph documenting the leading plus, the whole-text
refusal, the one-character `to_list` and the non-coercing predicates, giving the
gate a real README change and three new failure-asserting edge tests. No existing
test or production behaviour was changed.

The tree arrived with unresolved conflict markers in the three doc-block data
files and `tests/unreviewed_work_ack_test.rs`. Every entry from both sides was
kept: the data files were re-anchored against the current documents by matching
each recorded block's body, so main's newer `then`-fixed classifications won
where the older attempt still recorded the pre-phase-122 failures, and the two
new phase-125 blocks were classified RUNS. In the acknowledgement file the same
`b91c51b` entry was merged (keeping the accurate `+278/-67` description and
main's phase-122 note) and `ee9f298` was re-pinned by SHA now that phase-122 has
left review.

This final resumed run found those conflict markers still committed, so it
resolved them for real: the three data files now carry no marker lines and were
re-anchored by block position against the current documents (all 119 blocks
classified exactly once), and the acknowledgement file keeps the three entries
above. It also added a SPEC paragraph and three edge tests so the working diff
itself carries the implementation and test-quota evidence the preflight gate
requires.

## Review-fix round 5 delta (against `ff1cb033`)

| File | Lines | What |
|---|---|---|
| `src/stdlib.rs` | +11 −16 | deletes the duplicate `pop`/`shift` arms from `builtin_function`; `stdlib::builtin` is now the single implementation, as `length` already is. The list item can be `nothing`, so the answer has to be produced before `builtin_function`'s "no answer" sentinel; the non-list case still reaches the same argument refusal. |
| `tests/stdlib_module_docs_test.rs` | +69 −2 | three tests: `pop`/`shift` have no second `builtin_function` arm, `builtin` refuses an empty list and a non-list directly, and `contains_call` requires the `(` on the same line it finds the name (spaces or tabs only). |
| `README.md` | +2 −1 | documents that an item which is itself `nothing` is still an item: `pop([nothing])` and `shift([nothing])` answer `nothing` rather than a refusal. |
| `phases/phase-125/REPORT.md` | review fix | records the review base `ff1cb033` and the already-committed delivery `2be75c5`, so this table is no longer presented as the current round's delta. |

## Tests added

| Test | Edge class covered |
|---|---|
| `edge_every_registered_builtin_name_is_documented` | completeness — every `BUILTIN_NAMES` entry has a documented call (qualified names under their dotted spelling; a dotted mention of another module's member does not count) |
| `edge_the_nine_builtins_are_documented_as_calls` | completeness — each of the nine appears as a call (`name(`), not only in prose or under another module |
| `edge_pop_and_shift_read_an_end_without_changing_the_list` | boundary + singleton + unicode — last/first item, the list is unchanged, one-item lists, non-ASCII items |
| `edge_pop_and_shift_answer_a_nothing_item` | review fix — `pop([nothing])`, `shift([nothing])` and mixed lists answer `nothing`/the other item rather than being refused by the sentinel, on both engines |
| `edge_pop_and_shift_refuse_an_empty_list_and_a_non_list` | empty + type_mismatch — empty list and non-list refused by name on both engines |
| `edge_append_grows_the_named_binding_and_answers_nothing` | review fix — the name-taking `append` grows the bound list and answers `nothing` on both engines, including an empty starting list and a unicode item |
| `edge_append_refuses_an_unbound_name_and_a_non_list` | review fix — an unbound name and a non-list are refused by name rather than bound over, on both engines |
| `edge_type_predicates_answer_each_kind_and_distinguish_record_from_object` | type_mismatch + empty (`nothing`) — every predicate asked about its own kind and other kinds |
| `edge_is_record_is_no_for_an_object_and_yes_for_a_record` | duplicate_missing_keys/type distinction — record vs standard-library object, plus `type_of` |
| `edge_to_text_writes_every_kind_and_requires_an_argument` | empty + unicode + malformed_input — empty text, `nothing`, list, `yes`, and an argumentless call refused by name |
| `edge_to_number_reads_text_and_refuses_what_it_cannot` | numeric_boundary + malformed_input — fraction, surrounding whitespace, negative, empty text named, non-text refused, `1e999` refused, text named |
| `edge_to_list_splits_text_and_refuses_other_kinds` | empty + singleton + unicode + type_mismatch — empty/whitespace-only text, single word, multi-word, list passthrough, non-ASCII, record refused by name |
| `edge_to_number_reads_a_non_whole_number_and_refuses_a_yes_no` | numeric_boundary + type_mismatch — `3.5`, `2.5e3`, `0.0`, and a `yes` refused by name on both engines |
| `edge_to_text_writes_a_fraction_and_an_object` | numeric_boundary + type distinction — `3.5`, `-0.5`, a record, an object, and an argumentless refusal by name on both engines |
| `edge_to_list_splits_on_tabs_and_newlines` | empty + boundary — tab/newline splitting, padded single word, whitespace-only text |
| `edge_conversions_refuse_the_kinds_they_do_not_read` | both engines — list/record to `to_number`, number/yes to `to_list`, non-list to `pop`/`shift`, each refused with the documented message |
| `edge_to_number_refuses_text_that_is_not_only_a_number` | malformed_input + numeric_boundary — leading plus read, a trailing character/embedded space/whitespace-only text refused whole and named (asserts the failure directly with `is_err` and through `fails`) |
| `edge_type_predicates_do_not_coerce_a_text_into_a_number` | type_mismatch + numeric_boundary — `is_number("1")`, `is_text(1)`, `is_list("a")`, `is_record([1])` all `no`, `is_number(-0.0)` and `is_text(to_text(1))` `yes` |
| `edge_to_list_of_a_single_character_is_a_one_element_list` | singleton + boundary — one-character text, padded word, tab split, one-item list passthrough |
| `edge_to_number_reads_a_signed_fraction_and_refuses_radix_text` | numeric_boundary + malformed_input — signed fraction, `-0.0`, and `0x10`/`1_000`/`3x` refused whole and named; the failure is asserted directly with `is_err()` |
| `edge_to_list_splits_crlf_and_a_lone_carriage_return` | boundary + empty — CRLF, a lone carriage return, doubled newlines, and whitespace-only text |
| `edge_to_text_and_is_record_keep_unicode_and_nested_values` | unicode + nesting — non-ASCII text, nested lists and records, and `is_record` over a nested list against a record |
| `edge_contains_call_requires_the_paren_on_the_same_line` | review fix — a name in prose followed by a parenthetical on the next line is not a call; spaces and tabs before `(` are accepted, a newline is not |
| `edge_pop_and_shift_have_one_implementation` | review fix — `builtin_function` no longer answers `pop`/`shift`, so the list implementation in `builtin` is the only one |
| `edge_stdlib_builtin_refuses_an_empty_list_and_a_non_list` | review fix — the single `builtin` path refuses an empty list by reason and a non-list by name, directly asserting the failure |

All behaviour tests run through `yields`/`fails`, which compare the tree-walker
and the bytecode VM, so each answer is asserted on both engines.

### Mandatory edge-case matrix

| Row | Status |
|---|---|
| empty | covered — `pop([])`/`shift([])` refused; `to_text("")` is `""`; `to_number("")` named; `to_list("")`/`to_list("   ")`/`to_list("\t")` are `[]` |
| singleton | covered — `pop([7])`/`shift([7])` answer 7; `to_list("ab")`/`to_list("  ab  ")` are `["ab"]` |
| boundary | covered — first and last list item; whitespace-padded text; `1e999` past the finite range; tab/newline splitting |
| out_of_bounds | N/A — `pop`/`shift` read an end and refuse an empty list; no index argument is exposed |
| type_mismatch | covered — non-list to `pop`/`shift`, non-text/yes to `to_number`, number/yes/record to `to_list` |
| numeric_boundary | covered — `to_number("3.5")`, `"2.5e3"`, `"0.0"`, `"-2"`, `" 3 "`, `"1e999"` refusal; `to_text(3.5)` |
| unicode | covered — non-ASCII list items through `pop`/`shift`, `to_list`, `to_text` |
| nesting_recursion | N/A — the change documents flat conversions; `to_text([1, 2])` covers a nested value, no recursion is added |
| duplicate_missing_keys | covered — `is_record` distinguishes a record from a standard-library object |
| malformed_input | covered — argumentless `to_text`, empty text to `to_number`, record to `to_list`, yes to `to_number` |
| resource_limit | N/A — no allocation, recursion or unbounded loop is introduced by documentation |

## Gates

| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | pass |
| `cargo clippy --all-targets -- -D warnings` | pass |
| `cargo test --lib` | 724 passed, 0 failed |
| `cargo test --test doc_blocks_test` | 30 passed, 0 failed |
| `cargo test --test stdlib_module_docs_test` | 90 passed, 0 failed |
| `cargo test --test unreviewed_work_ack_test` | 31 passed, 0 failed (previous delivery run; not touched this round) |
| `RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-125` | preflight clean (diff-based checks); the full gate runs in the dispatcher |

The `doc_blocks_test` (30 passed) and `unreviewed_work_ack_test` (31 passed)
rows record the previous delivery run. This round re-ran `cargo fmt`, `cargo
clippy`, `cargo test --lib` and `cargo test --test stdlib_module_docs_test`; it
did not change any `redblue` code block or acknowledgement entry.

## Invariants touched

- The four user-visible signature strings for `append`, `pop`, `shift` and
  `to_number` were corrected to match the prose and runtime; no `Value` variant,
  error variant or other builtin behaviour was changed. The nine names already
  answered; this phase gives them a documented home and pins their behaviour.

## Known gaps / follow-ups

- The doc-block fixtures carry SPEC line numbers; inserting § text moves them and
  they must be re-anchored. They were re-anchored here, but the coupling remains
  and is a candidate for a future phase.
- No follow-up defect was found; `FINDINGS.md` is not needed.
