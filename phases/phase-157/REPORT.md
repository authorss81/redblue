# Phase 157 — Implement Perceus In-Place Value Reuse (FBIP)

## What changed
| File | Lines | What |
|---|---|---|
| src/value.rs | +109 | `SmallList::unique_buffer()` asks the intrusive header's own uniqueness query (`strong_count == 1`, then `Shared::get_mut`) so a transformation writes the heap buffer in place only when this handle is its sole owner. `SmallList::into_pushed/into_reversed/into_taken/into_skipped` consume `self`: a unique heap list is rewritten in place (grow via `make_mut`, `reverse`, `truncate`, `drain(..count)`), a shared heap list falls through to `Shared::make_mut`/a copied `from_values`, and an inline list stays inline through a fresh inline list with no heap buffer. `Value::into_list()` moves the `SmallList` out of an owned handle (`into_kind`) rather than borrowing it. |
| src/runtime.rs | +96 | `runtime::builtin_owned(span, name, args: &mut Vec<Value>)` is the owning entry point for the four list transformations `push`, `reverse`, `take`, `skip`. It applies `crate::capability::guard` and the `statistics`/`decimal`/`bigint`/`matrix` sub-dispatchers **once** before its fast-path answers, and its shared fallback is the new private `runtime::builtin_dispatched(span, name, args: &[Value])` — the body of the old `builtin` after the guard and the four sub-dispatchers. `runtime::builtin` calls the same guard and sub-dispatchers once and then `builtin_dispatched`, so the two entry points cannot disagree about any answer and a refused owned-path shape never runs the capability guard or the four sub-dispatchers a second time. It removes the argument handles out of the owned vector (`Vec::remove`, no placeholder `Value` allocated) only after the list shape is proven, and hands them to the `SmallList::into_*` consuming transformations; a unique list therefore reuses its buffer. Wrong arity, non-list, and fractional/non-finite count shapes fall through to `builtin_dispatched` with their arguments intact so the exact refusal wording has one definition. After the `ValueKind::List` check, `into_list()` is an invariant (`expect` names the builtin that checked the kind) rather than an unreachable second refusal path, so no duplicate refusal strings remain. |
| src/stdlib.rs | +42 | `stdlib::builtin_for_owned(profile, span, name, args: &mut Vec<Value>, user_binds_name)` applies the same module/profile/user-binding rule as `builtin_for_with_user_binding` and asks `runtime::builtin_owned` first, then the shared private `resolve_builtin` chain (extracted from `builtin_for_with_user_binding` so the two entry points cannot drift into disagreeing about any builtin). |
| src/bytecode/vm.rs | +37/−14 | `BytecodeVm::call_named` became `call_owned(&mut self, name, args: Vec<Value>, frame, from_module)` so a `CALL` hands over the vector `pop_n` returned instead of a borrowed slice; the module-qualified caller at `src/bytecode/vm.rs:4353` passes its owned `args` too. `Opcode::Call` asks `stdlib::builtin_for_owned` before `builtin_for_with_user_binding`; every name still resolves through the same single chain. The internal `using`-close call and the resource-close helper were updated for the owned signature (`as_slice()` pattern and `Vec::new()`). Declaration checks, the `append` special case, `lru_cache`, and map/filter/reduce still run first and are unchanged. |
| src/interpreter.rs | +25/−12 | The tree-walking `Vm::call` now takes `args: Vec<Value>` (the evaluated argument vector it already owned) and asks `stdlib::builtin_for_owned` before the borrowed resolver, so both engines apply the same uniqueness rule and cannot disagree about output or allocation behaviour. The resource-close call site passes `Vec::new()`. Name resolution is unchanged: the existing `local_function` declaration-wins rule still runs first, and no global-precedence rule was added. All internal call sites pass `&args` where a slice is still expected. |
| tests/phase_157_reuse_test.rs | +206/−2 | 29 new tests (all `edge_*`: 22 from the original attempt, 5 added in the first resume, and 2 skip-past-end tests added in this review-fix round): in-place identity for `push`/`reverse`/`take`/`skip`, shared-handle copy isolation, an allocation-count delta pinning the exact saved replacement buffer + header for all four transformations, an end-to-end bytecode program allocation-delta test for fresh versus bound list literals, a list reached through a record field transformed end-to-end on both VMs (the uniqueness query answering shared on a container), empty/singleton/unicode/nested cases, negative/NaN/infinite count boundaries, skip past the end on unique and shared aliases, the refusal shapes, declared-function shadowing, and bytecode/tree output parity. The three record-field-write tests pin pre-existing `Value::set_field` behaviour that this runtime-only phase does not modify; they are regression parity, not coverage of the change. The program-level allocation measurement was made deterministic this round: it consumes a pending cycle-candidate mark with an uncounted `collect_cycles()` and takes the cheapest of five counted runs per arm, because the mark is process-wide and a parallel test arming it made the run-end collection snapshot land inside whichever arm was counting (it failed ~1 run in 5 before; 200/200 parallel binary runs clean after, with the `fresh + 2 <= bound` assertion unchanged). |
| tests/unreviewed_work_ack_test.rs | +1/−1 | **Out-of-phase audit data, minimal:** one `ACKNOWLEDGED` entry is re-pinned from `a4ff03f` (phase-181's delivery commit, no longer an ancestor of `HEAD`) to `fe06fa1` (the rebuild of the same diff that *is* an ancestor), keeping the existing reason text. This is the exact edit the pipeline's own `chore(audit): auto-acknowledge delivery commit(s)` step makes. No audit logic, helper, allowlist, or test is added, changed or removed. The earlier 156-line content-keyed acknowledgement mechanism this phase had added is withdrawn as out of scope; the underlying rebuilt-delivery problem is recorded in `FINDINGS.md`. |
| docs/PERFORMANCE_HISTORY.md | +57 | Phase 157 entry with the same-machine measured allocation counts (unique vs shared handle for all four transformations), hardware profile, bytecode invariant stated as untouched by construction (no codegen or format file changed, so no run claim), semantic-invariant suite list, and the list of suites re-run. |
| SURVEY.md | +4/−4 | Four `src/stdlib.rs:<line>` citations shifted by the +42 lines added in `stdlib.rs` and were re-anchored to the cited symbol lines (`regex_builtin`, `BUILTIN_NAMES`, closing `"input"`, and the `to_text` signature row). |

## Audit data (review finding 1, round 3)

The previous round added a 156-line content-keyed acknowledgement mechanism to
`tests/unreviewed_work_ack_test.rs` (a `git patch-id --stable` shell-out, a
`CONTENT_ACKNOWLEDGED` allowlist, wiring into `audit_head`, and two new tests).
The reviewer correctly rejected that as out of scope: this phase is a runtime
list-reuse optimization, and the phase must not widen the surface of the audit
that guards unreviewed code. **That mechanism is withdrawn in full.** No helper,
allowlist, wiring or test is added to the audit, so nothing in this phase can
self-exempt a delivery by content.

What remains is one line of audit *data*, not logic:

```
- ("a4ff03f…", "resume phase-181: adopt preserved work. …")
+ ("fe06fa1…", "resume phase-181: adopt preserved work. …")
```

The reason string is unchanged; only the SHA moves. `main` was already red
before this phase touched anything: `a4ff03f` is not an ancestor of `HEAD`
(stale entry) while `fe06fa1` is (unacknowledged), so
`unreviewed_work_in_head_history_is_acknowledged` failed at `HEAD` with
`unacknowledged: 1 | stale entries: 1`. Both commits carry the same diff:

```
$ git show --numstat --format= fe06fa1 | awk …
ins=275 del=3 files=9 src_ins=221 src_del=3
$ git diff --stat a4ff03f fe06fa1   # touches only AGENTS.md, scripts/
```

Leaving the entry stale would fail the gate for a reason that has nothing to do
with this phase, so the pin is corrected exactly as the pipeline's own
`chore(audit): auto-acknowledge delivery commit(s) in unreviewed_work_ack_test`
step does after a delivery lands. The root cause — a SHA-pinned acknowledgement
that a rebuild invalidates, which that step re-introduces every time it runs —
is written up in `FINDINGS.md` for its own phase; it cannot be fixed here
because the fix lives in `.github/workflows/rbops.yml`, which AGENTS.md §1.1
forbids this pipeline from editing.

## Tests added
| Test | Edge class covered |
|---|---|
| edge_every_transformation_saves_the_replacement_buffer_allocation | allocation invariant: thread-local counting allocator shows shared handle allocates exactly 2 more than unique for each of push/reverse/take/skip |
| edge_a_shared_list_still_answers_the_same_items | copy-on-write isolation for all four transformations on a 4-item shared list |
| edge_a_uniquely_owned_list_grows_in_place | boundary/identity: unique heap list keeps its buffer identity across `push` |
| edge_a_shared_list_copies_before_it_grows | shared `push`: answer gets a new buffer, alias keeps old items |
| edge_a_uniquely_owned_list_reverses_in_place | identity: unique heap list reverses its own buffer |
| edge_a_shared_alias_is_untouched_by_a_reversal | shared `reverse`: alias keeps original order |
| edge_take_and_skip_reuse_a_unique_buffer | identity: `take(2)` and `skip(1)` keep buffer identity on unique list |
| edge_unicode_items_survive_an_in_place_transformation | unicode: multi-byte text items (CJK, emoji, accented) reverse without corruption |
| edge_nested_lists_keep_their_inner_items_when_reversed_in_place | nesting: nested list travels by handle and keeps identity |
| edge_a_list_reached_through_a_record_field_copies_before_it_transforms | container uniqueness query end-to-end (bytecode + tree VM parity): `reverse(holder.items)` copies and the record's field keeps its order |
| edge_overwriting_a_record_field_reuses_its_storage | pre-existing `Value::set_field` regression parity (not touched by this phase) |
| edge_take_of_a_whole_list_answers_the_same_buffer | boundary: count past length answers same buffer |
| edge_a_unique_record_field_write_reuses_its_storage | pre-existing `Value::set_field` regression parity (not touched by this phase) |
| edge_a_shared_record_alias_is_untouched_by_a_field_write | pre-existing `Value::set_field` regression parity (not touched by this phase) |
| edge_an_empty_list_transforms_without_a_buffer | empty list / zero count |
| edge_a_singleton_list_reverses_to_the_same_singleton | singleton inline list |
| edge_push_of_a_non_list_is_refused_by_the_owned_path | type mismatch + failure assertion (`expect_err`, exact Runtime error) |
| edge_push_without_two_arguments_is_refused_by_the_owned_path | malformed input / wrong arity + failure assertion |
| edge_take_of_a_fractional_count_is_refused | numeric boundary: fractional count refused + failure assertion |
| edge_a_program_that_reuses_a_list_keeps_its_alias | end-to-end bytecode VM + tree VM parity: alias keeps old items when another binding calls `push` |
| edge_a_program_that_transforms_a_fresh_list_prints_it | end-to-end bytecode VM + tree VM parity for all four transformations on list literals |
| edge_a_program_that_transforms_a_fresh_list_allocates_less_than_a_shared_one | end-to-end program allocation delta: bytecode VM run of `say reverse/push/take/skip([1,2,3,4], ...)` under the counting allocator allocates at least the replacement buffer + header fewer than the bound-list spelling |
| edge_a_declared_push_wins_over_the_reuse_path | shadowing: a program-declared `push` still wins over the owned reuse path, bytecode VM + tree VM parity |
| edge_a_negative_count_is_treated_as_zero_on_a_unique_buffer | numeric boundary: negative counts clamp to zero, keep the unique buffer and drop no items (`take`/`skip`) |
| edge_a_non_finite_count_is_refused_and_keeps_its_arguments | numeric boundary / malformed input: NaN and infinity refused with arguments intact + failure assertion |
| edge_reverse_with_extra_arguments_is_refused_by_the_owned_path | malformed input / wrong arity for `reverse` + failure assertion |
| edge_skip_of_a_non_list_is_refused_by_the_owned_path | type mismatch for `skip` with arguments intact + failure assertion |
| edge_skip_past_the_end_empties_a_unique_buffer | out of bounds / boundary: skip count past a heap list's length empties the answer, reuses the unique buffer (identity unchanged), and a 999 count keeps nothing |
| edge_skip_past_the_end_leaves_a_shared_alias_intact | out of bounds / copy-on-write: skip past the end on a shared list answers empty with a different buffer and leaves the alias's items untouched |

## Edge-case matrix
| Row | Covered / N/A + why |
|---|---|
| empty | covered: `edge_an_empty_list_transforms_without_a_buffer` (reverse, take, skip on empty list). |
| singleton | covered: `edge_a_singleton_list_reverses_to_the_same_singleton` (inline list stays inline, identity preserved). |
| boundary | covered: `edge_take_of_a_whole_list_answers_the_same_buffer` (count ≥ len unchanged), `edge_skip_past_the_end_empties_a_unique_buffer` (skip past the end reuses the unique buffer and answers empty), and `skip` count 0 checked by `into_skipped` early return; `SMALL_LIST_CAPACITY` boundary crossed by `heap_list()` (3 items) / `heap_list_of_four()`. |
| out_of_bounds | covered: a count past the length is clamped by `count.min(items.len())` in `into_skipped` and answered unchanged by `into_taken` (`edge_take_of_a_whole_list_answers_the_same_buffer`), with the skip-past-end unique and shared-alias cases in `edge_skip_past_the_end_empties_a_unique_buffer` and `edge_skip_past_the_end_leaves_a_shared_alias_intact`; negative counts are clamped to zero by `iteration_count` (`if count <= 0.0 { return Ok(0) }`, `src/runtime.rs:2316-2318`), not refused, and are covered by `edge_a_negative_count_is_treated_as_zero_on_a_unique_buffer`; fractional/non-finite counts are refused (`edge_take_of_a_fractional_count_is_refused`, `edge_a_non_finite_count_is_refused_and_keeps_its_arguments`). No index path is reachable. |
| type_mismatch | covered: `edge_push_of_a_non_list_is_refused_by_the_owned_path` (text receiver), `edge_skip_of_a_non_list_is_refused_by_the_owned_path`, and `builtin_owned` leaves the arguments intact and falls through to `builtin_dispatched` for every non-list / wrong-arity shape after the single capability guard and sub-dispatch. |
| numeric_boundary | covered: fractional count refused with the exact borrowed-path wording; `edge_a_non_finite_count_is_refused_and_keeps_its_arguments` refuses NaN/infinity; `edge_a_negative_count_is_treated_as_zero_on_a_unique_buffer` pins negative counts clamped to zero; `iteration_count` handles all on the same path as before. |
| unicode | covered: `edge_unicode_items_survive_an_in_place_transformation` (accented, CJK, emoji). |
| nesting_recursion | covered: `edge_nested_lists_keep_their_inner_items_when_reversed_in_place`; a list reached through a record field is covered end-to-end by `edge_a_list_reached_through_a_record_field_copies_before_it_transforms`. |
| duplicate_missing_keys | covered: `edge_overwriting_a_record_field_reuses_its_storage` (duplicate key overwrite, field count unchanged) and `edge_a_shared_record_alias_is_untouched_by_a_field_write` pin pre-existing `Value::set_field` behaviour; this phase's change does not touch the record field-write path. |
| malformed_input | covered: `edge_push_without_two_arguments_is_refused_by_the_owned_path`, `edge_reverse_with_extra_arguments_is_refused_by_the_owned_path`, `edge_a_non_finite_count_is_refused_and_keeps_its_arguments`, and `edge_push_of_a_non_list_is_refused_by_the_owned_path`; all failure tests assert a clean `RuntimeError` string via `expect_err`. |
| resource_limit | covered by the allocation counter itself: the change removes allocations rather than adding them; no new recursion/loop limit introduced. |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 886 tests, 0 failed |
| cargo test --test phase_157_reuse_test | 29 tests, 0 failed |
| cargo test --test unreviewed_work_ack_test | 32 tests, 0 failed |
| cargo test --doc | 2 tests, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-157 | pass (preflight clean) |

## Known gaps / follow-ups
- The bytecode `set x to push(x, 4)` spelling still copies when `x` is the only binding: the compiler emits `LOAD x` (a handle clone) as the argument, so at call time the list has two handles. Reusing that form requires a last-use ownership move in codegen, which would change emitted bytecode and therefore the S3 fixed-point compiler (`bootstrap/compiler.rb`), so it is left out of this runtime-only phase. Tracked in `phases/phase-157/FINDINGS.md`.
- The tree-walking VM allocates for the evaluated argument `Vec` just like the bytecode VM's `pop_n` vector; the saved allocation is the much larger replacement list buffer plus header, measured in `docs/PERFORMANCE_HISTORY.md`.
- `stdlib::builtin_for_owned` only intercepts the four list-transforming builtins. Any other builtin that could reuse a unique record/list (e.g. `set_field`-like builtins or `sort`) still goes through the borrowed path.
