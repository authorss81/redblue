# Phase 157 — Implement Perceus In-Place Value Reuse (FBIP)

## What changed
| File | Lines | What |
|---|---|---|
| src/value.rs | +109 | `SmallList::unique_buffer()` asks the intrusive header's own uniqueness query (`strong_count == 1`, then `Shared::get_mut`) so a transformation writes the heap buffer in place only when this handle is its sole owner. `SmallList::into_pushed/into_reversed/into_taken/into_skipped` consume `self`: a unique heap list is rewritten in place (grow via `make_mut`, `reverse`, `truncate`, `drain(..count)`), a shared heap list falls through to `Shared::make_mut`/a copied `from_values`, and an inline list stays inline through a fresh inline list with no heap buffer. `Value::into_list()` moves the `SmallList` out of an owned handle (`into_kind`) rather than borrowing it. |
| src/runtime.rs | +69/−3 | `runtime::builtin_owned(span, name, args: &mut Vec<Value>)` is the owning entry point for the four list transformations `push`, `reverse`, `take`, `skip`. It applies `crate::capability::guard` and the `statistics`/`decimal`/`bigint`/`matrix` sub-dispatchers before its fast-path answers, matching `runtime::builtin`. It removes the argument handles out of the owned vector (`Vec::remove`, no placeholder `Value` allocated) only after the list shape is proven, and hands them to the `SmallList::into_*` consuming transformations; a unique list therefore reuses its buffer. Wrong arity, non-list, and fractional/negative count shapes fall back to `runtime::builtin` with their arguments intact so the exact refusal wording has one definition; an impossible failed `into_list` reports the same refusal directly instead of falling back with a drained vector. |
| src/stdlib.rs | +42 | `stdlib::builtin_for_owned(profile, span, name, args: &mut Vec<Value>, user_binds_name)` applies the same module/profile/user-binding rule as `builtin_for_with_user_binding` and asks `runtime::builtin_owned` first, then the shared private `resolve_builtin` chain (extracted from `builtin_for_with_user_binding` so the two entry points cannot drift into disagreeing about any builtin). |
| src/bytecode/vm.rs | +37/−14 | `BytecodeVm::call_named` became `call_owned(&mut self, name, args: Vec<Value>, frame, from_module)` so a `CALL` hands over the vector `pop_n` returned instead of a borrowed slice; the module-qualified caller at `src/bytecode/vm.rs:4353` passes its owned `args` too. `Opcode::Call` asks `stdlib::builtin_for_owned` before `builtin_for_with_user_binding`; every name still resolves through the same single chain. The internal `using`-close call and the resource-close helper were updated for the owned signature (`as_slice()` pattern and `Vec::new()`). Declaration checks, the `append` special case, `lru_cache`, and map/filter/reduce still run first and are unchanged. |
| src/interpreter.rs | +25/−12 | The tree-walking `Vm::call` now takes `args: Vec<Value>` (the evaluated argument vector it already owned) and asks `stdlib::builtin_for_owned` before the borrowed resolver, so both engines apply the same uniqueness rule and cannot disagree about output or allocation behaviour. The resource-close call site passes `Vec::new()`. Name resolution is unchanged: the existing `local_function` declaration-wins rule still runs first, and no global-precedence rule was added. All internal call sites pass `&args` where a slice is still expected. |
| tests/phase_157_reuse_test.rs | +648 | 22 new tests (all `edge_*`): in-place identity for `push`/`reverse`/`take`/`skip`, shared-handle copy isolation, an allocation-count delta pinning the exact saved replacement buffer + header for all four transformations, an end-to-end bytecode program allocation-delta test for fresh versus bound list literals, record field-write reuse through `Shared::make_mut`, empty/singleton/unicode/nested cases, the three refusal shapes, declared-function shadowing, and bytecode/tree output parity. |
| docs/PERFORMANCE_HISTORY.md | +48 | Phase 157 entry with the same-machine measured allocation counts (unique vs shared handle for all four transformations), hardware profile, bytecode fixed-point statement, and the list of suites re-run. |
| SURVEY.md | +4/−4 | Four `src/stdlib.rs:<line>` citations shifted by the +42 lines added in `stdlib.rs` and were re-anchored to the cited symbol lines (`regex_builtin`, `BUILTIN_NAMES`, closing `"input"`, and the `to_text` signature row). |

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
| edge_overwriting_a_record_field_reuses_its_storage | record path: overwriting a duplicate field reuses field storage and does not add a row |
| edge_take_of_a_whole_list_answers_the_same_buffer | boundary: count past length answers same buffer |
| edge_a_unique_record_field_write_reuses_its_storage | record path: unique record field write reuses storage |
| edge_a_shared_record_alias_is_untouched_by_a_field_write | record copy-on-write isolation |
| edge_an_empty_list_transforms_without_a_buffer | empty list / zero count |
| edge_a_singleton_list_reverses_to_the_same_singleton | singleton inline list |
| edge_push_of_a_non_list_is_refused_by_the_owned_path | type mismatch + failure assertion (`expect_err`, exact Runtime error) |
| edge_push_without_two_arguments_is_refused_by_the_owned_path | malformed input / wrong arity + failure assertion |
| edge_take_of_a_fractional_count_is_refused | numeric boundary: fractional count refused + failure assertion |
| edge_a_program_that_reuses_a_list_keeps_its_alias | end-to-end bytecode VM + tree VM parity: alias keeps old items when another binding calls `push` |
| edge_a_program_that_transforms_a_fresh_list_prints_it | end-to-end bytecode VM + tree VM parity for all four transformations on list literals |
| edge_a_program_that_transforms_a_fresh_list_allocates_less_than_a_shared_one | end-to-end program allocation delta: bytecode VM run of `say reverse/push/take/skip([1,2,3,4], ...)` under the counting allocator allocates at least the replacement buffer + header fewer than the bound-list spelling |
| edge_a_declared_push_wins_over_the_reuse_path | shadowing: a program-declared `push` still wins over the owned reuse path, bytecode VM + tree VM parity |

## Edge-case matrix
| Row | Covered / N/A + why |
|---|---|
| empty | covered: `edge_an_empty_list_transforms_without_a_buffer` (reverse, take, skip on empty list). |
| singleton | covered: `edge_a_singleton_list_reverses_to_the_same_singleton` (inline list stays inline, identity preserved). |
| boundary | covered: `edge_take_of_a_whole_list_answers_the_same_buffer` (count ≥ len unchanged) and `skip` count 0 checked by `into_skipped` early return; `SMALL_LIST_CAPACITY` boundary crossed by `heap_list()` (3 items) / `heap_list_of_four()`. |
| out_of_bounds | covered by the iteration count refusal (`edge_take_of_a_fractional_count_is_refused`) and by `count.min(items.len())` in `into_skipped`; negative counts rejected by `iteration_count`, not indexed. |
| type_mismatch | covered: `edge_push_of_a_non_list_is_refused_by_the_owned_path` (text receiver), and `builtin_owned` leaves the arguments intact and falls through to `builtin` for every non-list / wrong-arity shape after the capability guard and sub-dispatchers. |
| numeric_boundary | covered: fractional count refused with the exact borrowed-path wording; `iteration_count` handles negative/NaN/infinite counts on the same path as before. |
| unicode | covered: `edge_unicode_items_survive_an_in_place_transformation` (accented, CJK, emoji). |
| nesting_recursion | covered: `edge_nested_lists_keep_their_inner_items_when_reversed_in_place`; record paths pinned by the two record tests. |
| duplicate_missing_keys | covered: `edge_overwriting_a_record_field_reuses_its_storage` (duplicate key overwrite, field count unchanged) and shared-alias record write. |
| malformed_input | covered: `edge_push_without_two_arguments_is_refused_by_the_owned_path` and `edge_push_of_a_non_list_is_refused_by_the_owned_path`; all three failure tests assert a clean `RuntimeError` string via `expect_err`. |
| resource_limit | covered by the allocation counter itself: the change removes allocations rather than adding them; no new recursion/loop limit introduced. |

## Gates
| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib | 886 tests, 0 failed |
| cargo test --test phase_157_reuse_test | 22 tests, 0 failed |
| cargo test --doc | 2 tests, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-157 | pass |

## Known gaps / follow-ups
- The bytecode `set x to push(x, 4)` spelling still copies when `x` is the only binding: the compiler emits `LOAD x` (a handle clone) as the argument, so at call time the list has two handles. Reusing that form requires a last-use ownership move in codegen, which would change emitted bytecode and therefore the S3 fixed-point compiler (`bootstrap/compiler.rb`), so it is left out of this runtime-only phase. Tracked in `phases/phase-157/FINDINGS.md`.
- The tree-walking VM allocates for the evaluated argument `Vec` just like the bytecode VM's `pop_n` vector; the saved allocation is the much larger replacement list buffer plus header, measured in `docs/PERFORMANCE_HISTORY.md`.
- `stdlib::builtin_for_owned` only intercepts the four list-transforming builtins. Any other builtin that could reuse a unique record/list (e.g. `set_field`-like builtins or `sort`) still goes through the borrowed path.
