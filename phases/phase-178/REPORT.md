# Phase 178 — Cycle-Safe Structural Deep Equality & Stable Hashing

## Reproduced finding

`Value`'s `PartialEq` recursed through `SmallList`/`Fields` with no record of
the pairs it had already entered. A record that reaches itself through a field
holding a function whose captured scope holds the record again made `==`
descend forever. Smallest command that showed it (the first test in the new
suite builds two such records and compares them):

```
$ cargo test --test phase_178_structural_equality_test
thread 'edge_identical_self_cycles_compare_equal' has overflowed its stack
fatal runtime error: stack overflow, aborting
signal: 6, SIGABRT: process abort signal
```

`equality` in `src/runtime.rs` also ran `find_mixed_kinds` before comparing, and
that scan recursed through record/object/list fields, so a directly
self-referential record (`record.self == record`) overflowed there first.
Deeply nested non-cyclic values overflowed the same way in both walks and in
`group_value_hash`. Dropping a 20,000-deep chain of lists also recursed
through `Drop` until the stack was gone.

## What changed

| File | Lines | What |
|---|---|---|
| src/value.rs | +414 −46 | `PartialEq for Value` delegates to `structural_eq`, an explicit-work-list (iterative) structural comparison with a visited set of container pairs. The `Function` arm now checks each captured scope's field count through `queue_scope`, so a strict-subset scope can no longer compare equal to its superset. Shared/identical handles (inline list owner, heap list storage, `Shared::ptr_eq` fields, matching `Arc<captured>`) short-circuit before walking, and the visited set is created lazily only on the first container entry. `Value` now implements an iterative `Drop`: a last strong handle harvests its children (`SmallList` inline/heap, record/object `Fields`, function captured scopes and `LruCache` entries) onto an explicit work list, so a 20,000-deep chain is released without one recursive `Drop` frame per level. Five `src/value.rs` internal tests updated to the `ManuallyDrop` handle constructor when the work was resumed onto `main`. |
| src/intrusive.rs | +34 −0 | `Shared::into_inner` moves the payload out when a compare-exchange claims the last strong count, leaving the header alive for any outstanding `SharedWeak` and making the iterative child harvest sound. |
| src/runtime.rs | +798 −162 | `find_mixed_kinds` is an explicit work-list walk over list/record/object children with a visited-pair set, replacing the recursive helpers. Mismatched-length lists no longer queue every cross pair: repeated scalar kinds collapse to one representative per kind, tail containers are all scanned against compatible containers of the other list, and the 2,000,000-candidate-pair budget bounds the scan, reporting a clean `Runtime` error. `group_value_hash` is an explicit task/result-stack walk preserving exact previous hash values, with an active-path cycle guard returning `HASH_CYCLE_LIMIT`. `LruCache::into_entries` supports the iterative function-drop path. Internal tests cover cyclic mixed-kind refusal, 20,000-deep hash/equality agreement, a 1,000 vs 200,001 scalar tail, the container scan limit, and same-kind tail containers with different nested mixes. |
| tests/phase_178_structural_equality_test.rs | +692 −0 | Host-built self-cycle, direct record cycle, cyclic object/list equality tests; 20,000-deep `Value` equality and both-engine `is`/`is in` tests; captured-scope length tests on host and both engines; identity-comparison allocation counter test (0 allocations); natural 20,000/50,000-deep drop tests and a language-level reassignment drop test; non-finite refusal and signed-zero tests. A `serial()` guard keeps one large value graph alive at a time inside this binary: the process-global cycle collector walks every thread's registry, so concurrent 20,000-deep graphs made the binary take over eight minutes instead of under two seconds. |
| phases/phase-178/FINDINGS.md | updated | Records the missing canonical cyclic hash (`group_value_hash` refuses cycles via `HASH_CYCLE_LIMIT`), direct `PartialEq` on `FunctionValue`/`SmallList`, and other recursive walkers. Removes the deep-drop gap now fixed here. |

## Tests added

| Test | Edge class covered |
|---|---|
| tests/phase_178_structural_equality_test.rs `edge_identical_self_cycles_compare_equal` | nesting_recursion: `r == r` and two separately built self-cycles holding `1` compare equal without stack overflow |
| tests/phase_178_structural_equality_test.rs `edge_differing_cycles_compare_unequal` | nesting_recursion, type_mismatch: cycles holding `1` vs `2` are unequal; a difference below the cycle is still found |
| tests/phase_178_structural_equality_test.rs `edge_direct_record_cycle_compares_without_overflow` | nesting_recursion: a record whose field map holds itself equals itself and an identical build, and is unequal to one differing in another field |
| tests/phase_178_structural_equality_test.rs `edge_cyclic_object_and_list_compare_without_overflow` | nesting_recursion: self-referential `Object` and heap `List` values compare equal to themselves and twins, and unequal when another field/item differs |
| tests/phase_178_structural_equality_test.rs `edge_deeply_nested_lists_compare_without_stack_overflow` | resource_limit, boundary, out_of_bounds (depth): 20,000-deep list chains compare equal, find a differing leaf, and drop naturally through the iterative `Drop` |
| tests/phase_178_structural_equality_test.rs `edge_deep_lists_compare_through_is_and_in_on_both_engines` | nesting_recursion, resource_limit: both engines build 20,000-deep lists, answer `is`, `is in [y]`, `is in [42]`, and then drop both chains by reassigning the bindings |
| tests/phase_178_structural_equality_test.rs `edge_function_capture_scope_length_decides_equality` | boundary, duplicate_missing_keys: host-built closures with the same name/params and captured scopes of 1 vs 2 fields are unequal in both directions; equal counts and fields compare equal |
| tests/phase_178_structural_equality_test.rs `edge_same_named_closures_over_different_scope_sizes_are_unequal` | nesting_recursion, boundary: source-level same-named closures from branches capturing different scope sizes answer `no` on both engines |
| tests/phase_178_structural_equality_test.rs `edge_identity_comparisons_allocate_no_work_buffers` | resource_limit, empty/zero: cloned record/list/scalar comparisons allocate 0 work buffers through the pointer-identity fast path |
| tests/phase_178_structural_equality_test.rs `edge_deep_chains_drop_without_stack_overflow` | resource_limit, nesting_recursion: 50,000 inline lists, 20,000 heap-backed lists and 20,000 nested records are dropped by their last handle without stack overflow |
| tests/phase_178_structural_equality_test.rs `edge_language_drops_a_deep_chain_when_the_binding_is_reassigned` | resource_limit, nesting_recursion: a language program builds a 20,000-deep chain and reassigns the binding on both engines; the process finishes cleanly |
| tests/phase_178_structural_equality_test.rs `edge_record_field_order_does_not_affect_equality` | duplicate_missing_keys: `{a:1,b:2} == {b:2,a:1}` keeps `IndexMap`'s order-insensitive rule |
| tests/phase_178_structural_equality_test.rs `edge_non_finite_numbers_are_refused_on_both_engines` | numeric_boundary, malformed_input (asserts a failure): `Value::number` refuses `NaN`/`±infinity`; `0 / 0` and `1 / 0` are refused with an error mentioning "zero" by both engines |
| tests/phase_178_structural_equality_test.rs `edge_negative_zero_equals_positive_zero` | numeric_boundary, empty/zero: `-0.0 == 0.0`, `0.0 == -0.0`, and `-0.0 == -0.0` |
| tests/phase_178_structural_equality_test.rs `edge_identical_empty_cycles_compare_equal` | empty, nesting_recursion: record and object cycles around `nothing` equal themselves and twins; an empty cycle differs from one holding a number |
| tests/phase_178_structural_equality_test.rs `edge_cycles_of_different_kinds_compare_unequal` | type_mismatch, nesting_recursion: record, object and list cycles holding the same scalar are pairwise unequal; same-kind cycles differing at the leaf are unequal |
| tests/phase_178_structural_equality_test.rs `edge_deep_mixed_kind_equality_is_refused_on_both_engines` | type_mismatch, nesting_recursion, malformed_input (asserts a failure): `is` between 50-deep chains around a date and a number is refused with a clean error on both engines |
| src/runtime.rs `runtime::tests::edge_mixed_kind_scan_terminates_on_a_cyclic_record` | nesting_recursion, type_mismatch (asserts a failure): scan crosses the back-edge and still finds the date/number refusal; equal cyclic records answer `yes` |
| src/runtime.rs `runtime::tests::edge_mixed_kind_scan_terminates_on_cyclic_object_and_list` | nesting_recursion, type_mismatch (asserts a failure): decimal/number mixes below a cycle in objects and lists are refused naming both kinds |
| src/runtime.rs `runtime::tests::edge_deep_equal_lists_hash_the_same` | resource_limit, boundary: two 20,000-deep list chains compare equal and hash the same; a differing leaf compares unequal and hashes differently; chains drop naturally |
| src/runtime.rs `runtime::tests::edge_unequal_large_scalar_lists_find_a_mixed_tail_in_linear_time` | resource_limit, out_of_bounds (length): 1,000-element vs 200,001-element list tail finds the decimal/number mix without queueing the cross product |
| src/runtime.rs `runtime::tests::edge_unpaired_container_scan_reports_a_clean_limit_error` | resource_limit, malformed_input (asserts a failure): a 1,000 vs 4,000 list of distinct-named objects exceeds the 2,000,000 examined-pair budget and returns a clean `Runtime` error naming the scan limit; repeated same-kind containers within the budget are answered |
| src/runtime.rs `runtime::tests::edge_same_kind_tail_containers_are_all_scanned_for_mixed_fields` | type_mismatch, nesting_recursion (asserts a failure): list and record tails whose later same-kind container holds a decimal still report the decimal/number refusal instead of collapsing the container away |

## Gates

| Gate | Result |
|---|---|
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass (`Finished dev profile`) |
| cargo test --lib | 928 passed, 0 failed, 0 ignored (10.63s) |
| cargo test --test phase_178_structural_equality_test | 17 passed, 0 failed, 0 ignored (1.79s) |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh phase-178 | PREFLIGHT CLEAN |

## Edge-case matrix

- empty — covered: zero/empty scalar comparisons are unchanged (`Nothing`, `Number`, `Text`, `YesNo` arms); `edge_negative_zero_equals_positive_zero` pins the zero case, and the identity allocation test covers no-allocation comparison.
- singleton — covered: the direct record cycle holds two fields; a one-element list chain is the deep-nesting shape, and a 1-field captured scope is the minimal strict-subset case.
- boundary — covered: 1 vs 2 captured scope fields, 1,000 vs 200,001 list lengths, 20,000-deep chain leaf comparisons, and shared-handle identity fast paths.
- out_of_bounds — N/A for indexing; length mismatch is covered by the unpaired-tail tests and the container scan budget error.
- type_mismatch — covered: cyclic record/object/list scans assert mixed date/decimal vs number pairs are refused naming both kinds; `_ => false` keeps unequal kinds unequal.
- numeric_boundary — covered: `NaN`/`±infinity` refused at construction, `0 / 0` and `1 / 0` refused on both engines, `-0.0 == 0.0`.
- unicode — N/A: no text transformation is added; `Text` equality is still `SmallString` equality and text still hashes by bytes.
- nesting_recursion — covered: self-cycle through closure, direct record cycle, cyclic object, cyclic list, bisimilar cycles, differing cycles, 20,000-deep lists on both engines for equality/membership/drop, 20,000-deep hashing and iterative drop of 50,000 inline lists/20,000 heap lists/20,000 records.
- duplicate_missing_keys — covered: field maps compare by name and count; captured function scopes compare by name and count; `edge_record_field_order_does_not_affect_equality` pins order independence and the cyclic scan asserts the key-missing skip path.
- malformed_input — covered: `0 / 0` and `1 / 0` are refused on both engines with a named error; the mixed-kind scan budget returns a clean `Runtime` error.
- resource_limit — covered: equality, mixed-kind scan (with bounded pair budget) and hashing are heap-bounded explicit work lists; visited-pair sets bound cyclic re-entry; iterative `Drop` releases deep inline/heap/record chains.

## Invariants touched

- `Value` equality keeps `IndexMap`'s order-insensitive field comparison, deque logical equality, object-text equality, and the whole `ValueKind` arm table; the traversal is iterative and each captured scope now compares its field count as well as its names.
- Pointer-identity fast paths return equal only for the same storage (same inline owner, same heap `Shared`, same `Fields`, same `Arc<captured>` with equal name/params/scope count), which preserves the previous structural result while avoiding work.
- `equality`/`membership` still refuse mixed date/duration/decimal vs number, now through cyclic and 20,000-deep values, with a clean error past the mixed-scan pair budget.
- `group_value_hash` emits the same hash values as before, folded in the same child order; only the traversal changed from recursion to an explicit task/result stack.
- `Value` drop order releases each child handle exactly once; shared payloads are only taken when the last strong handle can be claimed, leaving `SharedWeak` handles valid and unable to upgrade.

## Known gaps / follow-ups

- `group_value_hash` is iterative for depth and refuses a cyclic value (only
  constructible by a host/FFI embedding; the language copies on write and cannot
  build one) with `HASH_CYCLE_LIMIT` instead of expanding forever. A canonical
  hash consistent with coinductive equality for cycles of different periods is
  not addressed here; recorded in `FINDINGS.md`.
- `PartialEq for FunctionValue` and `PartialEq for SmallList` are no longer on
  `Value`'s equality path; a host comparing those types directly still
  recurses. Recorded in `FINDINGS.md`.
- The mixed-kind scan's unpaired container cross product is capped at
  2,000,000 examined candidate pairs and reports a clean `Runtime` error rather
  than spinning; repeated scalar kinds collapse, so ordinary large unequal
  scalar lists stay linear, while tail containers are all scanned because the
  recursive arm descends into their fields.
