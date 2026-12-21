# Phase 159 — Implement Per-Fiber Regional Bump Arenas for `rbos` & Isolated Tasks

## Finding reproduced

`src/runtime.rs` had no scoped arena allocator API for short-lived fiber or
simulator tasks:

```bash
$ grep -n "RegionArena\|ArenaScope\|ArenaSlice\|arena" src/runtime.rs
# exit 1: no matches
```

The failing-first test was `tests/phase_159_fiber_arena_test.rs`. Before the
change it failed to compile for the right reason:

```
error[E0432]: unresolved import `redblue::RegionArena`
  --> tests/phase_159_fiber_arena_test.rs:12:22
   |
12 | use redblue::{Error, RegionArena, Span};
   |                      ^^^^^^^^^^^ no `RegionArena` in the root
```

## What changed
| File | Lines | What |
|---|---|---|
| src/runtime.rs | +537 −1 | Added `RegionArena`, `ArenaSlice`, and `ArenaScope`. `RegionArena` owns a fixed byte budget allocated once in `try_new` with `alloc_zeroed` and a base address aligned to `MAX_SUPPORTED_ALIGNMENT` (16), so creating an arena does not fault the whole budget in on platforms that map fresh zero pages lazily, every readable byte is initialised, and an aligned offset is also an aligned address. `try_new` refuses a capacity above the documented `MAX_CAPACITY` (1 GiB) or a failed allocation as a clean `RuntimeError` instead of accepting an overcommitted multi-GiB request that later becomes an OOM kill. `alloc`/`alloc_bytes` hand out aligned byte ranges by advancing one cursor with no heap traffic, and refuse an alignment past `MAX_SUPPORTED_ALIGNMENT` cleanly. Every scope opens a *generation* that `alloc` stamps into the handle alongside the arena id, and `slice`/`slice_mut` refuse a handle with distinct messages for a foreign arena or a retired generation (rewound scope or reset arena), carrying the caller's `span` — so a handle from a rewound or reset region stays stale even after the arena reissues the very same offset to the next task, and a handle from one task's arena can never read or write another task's bytes. The range check in `live_end` is documented as a defensive guard: the generation check is the reachable refusal. `ArenaSlice` has a hand-written deterministic `Debug` that omits the internal arena id. `ArenaScope` records the cursor, allocation count and its generation, and rewinds/reclaims all three in `Drop`, so normal exit, returned errors and panics all reclaim the task's region; nested scopes retire only their own generation, which keeps an outer scope's live handles readable, and the 64-slot generation reservation plus LIFO pop keeps nesting past the old 32-scope depth allocation-free and teardown O(1). Exhausting the budget or passing an invalid alignment returns a clean `Error::Runtime` naming the arena without changing the cursor. |
| src/lib.rs | +1 | Re-exports `ArenaScope`, `ArenaSlice`, and `RegionArena` from the private `runtime` module for `rbos`/host callers and tests. |
| tests/phase_159_fiber_arena_test.rs | +833 | 17 integration tests covering O(1) scope rewind and byte reuse, nested scopes, budget exhaustion, zero-size/zero-capacity boundaries, unaddressable `try_new` capacity, invalid and over-maximum alignments, address-level alignment for 1/2/4/8/16, returned-error and panic unwinding, stale-slice refusal including reuse of a reclaimed offset, mutable `slice_mut` write-through and stale refusal with caller span, unique cross-arena error wording, unicode byte round-trip, isolation between task arenas, explicit reset, zero global-heap allocations during bump allocation, and zero heap traffic for 40 nested scopes. |

## Tests added
| Test | Edge class covered |
|---|---|
| edge_a_scope_reclaims_every_allocation_when_it_ends | boundary / O(1) reset: 4,096 allocations rewind to cursor 0, allocation count 0, first offset reused |
| edge_nested_scopes_reclaim_only_their_own_allocations | nesting: three nested scopes reclaim only their own bytes and keep outer data live |
| edge_arena_exhaustion_is_a_catchable_runtime_error | resource_limit / failure assertion: overflow returns `Error::Runtime` at the call site, cursor unchanged, oversized size is clean, smaller allocation still fits |
| edge_zero_size_and_zero_capacity_are_clean_boundaries | empty / zero: zero-byte allocation succeeds without moving the cursor, zero-capacity arena refuses one byte cleanly |
| edge_invalid_alignment_is_refused_without_changing_the_cursor | malformed input / numeric boundary: alignment 0 and non-powers-of-two refused cleanly, valid alignment pads to offset 8 |
| edge_allocated_ranges_are_address_aligned | alignment / out_of_bounds: slices requested at 1/2/4/8/16 are aligned in address (not merely offset), and an alignment past the supported maximum is refused without moving the cursor |
| edge_a_failed_task_unwinds_and_rewinds_its_scope | failure unwinding: returned error and caught panic both drop the scope and rewind the arena |
| edge_slices_from_a_rewound_scope_are_refused_cleanly | out_of_bounds / stale handle: a slice from a rewound scope is a clean arena `RuntimeError` at the caller's span, never a panic; the same offset is then reissued to a fresh allocation and the stale handle is *still* refused |
| edge_handles_stay_stale_after_their_bytes_are_reused | stale handle / reuse after rewind and after reset: offset 0 is reissued to a new generation and the old handle is refused; an inner scope's rewind does not retire an outer scope's live handle |
| edge_unicode_bytes_round_trip_through_arena_allocations | unicode: accented, CJK, emoji, RTL and empty text round-trip byte for byte; rewound handles refused |
| edge_separate_task_arenas_are_isolated | isolation: exhausting one task arena leaves another task's arena and data untouched |
| edge_a_handle_from_one_arena_is_refused_by_another | isolation / cross-arena handle: fresh arenas share generation and offset, yet a handle from arena A is refused for both read and mutation by arena B while staying valid in arena A |
| edge_reset_reclaims_the_whole_arena_and_refuses_old_slices | boundary / reset: direct aligned allocation, reset reclaims all bytes, old slices refused, offset 0 reusable |
| edge_deeply_nested_scopes_do_not_touch_the_heap | nesting / resource_limit: 40 nested scopes stay allocation-free and rewind fully, covering the depth past the old 32-scope reservation |
| edge_allocations_do_not_use_the_global_heap | resource_limit / allocation invariant: 1,000 bump allocations and writes perform zero global allocator calls |
| edge_slice_mut_writes_through_and_refuses_stale_handles_with_span | mutation / stale handle / numeric boundary: `scope.slice_mut` writes are observed by a later `slice`; `slice_mut` on the same handle after scope rewind and after `arena.reset` returns a stale arena `RuntimeError` carrying the caller's exact span, while a live direct `slice_mut` writes through |
| edge_arena_unaddressable_capacity_is_a_clean_error | resource_limit / numeric boundary: `try_new(MAX_CAPACITY + 1)` and `try_new(usize::MAX)` return a clean capacity `RuntimeError` without panicking, overflowing, or attempting the allocation, while `try_new(64)` succeeds with the exact capacity |

## Edge-case matrix
| Row | Covered / N/A + why |
|---|---|
| empty | covered: `edge_zero_size_and_zero_capacity_are_clean_boundaries` (zero-byte allocation, zero-capacity arena) and the empty text case in `edge_unicode_bytes_round_trip_through_arena_allocations`. |
| singleton | covered: `edge_separate_task_arenas_are_isolated` (one slice in the second arena) and `edge_slices_from_a_rewound_scope_are_refused_cleanly` (single allocation then rewind). |
| boundary | covered: `edge_a_scope_reclaims_every_allocation_when_it_ends` (rewind to offset 0), `edge_reset_reclaims_the_whole_arena_and_refuses_old_slices` (reset and reuse), `edge_zero_size_and_zero_capacity_are_clean_boundaries` (zero size/capacity), and `edge_separate_task_arenas_are_isolated` (exactly full budget). |
| out_of_bounds | covered: `edge_slices_from_a_rewound_scope_are_refused_cleanly` (including reuse of the reclaimed offset), `edge_handles_stay_stale_after_their_bytes_are_reused` (reuse after rewind and after reset), and the stale slices after reset in `edge_reset_reclaims_the_whole_arena_and_refuses_old_slices`; `alloc` refuses past-budget requests without indexing or panicking. |
| type_mismatch | N/A — the primitive is byte-oriented (`usize` sizes/alignments and `&[u8]`) and exposes no typed-value coercion path. |
| numeric_boundary | covered: `edge_arena_exhaustion_is_a_catchable_runtime_error` (usize::MAX request uses checked arithmetic and fails cleanly), `edge_arena_unaddressable_capacity_is_a_clean_error` (`try_new` refuses capacities past `MAX_CAPACITY` and `usize::MAX` cleanly), `edge_invalid_alignment_is_refused_without_changing_the_cursor` (zero/non-power-of-two alignment), `edge_allocated_ranges_are_address_aligned` (alignment past the supported maximum), and zero-size/capacity boundaries. |
| unicode | covered: `edge_unicode_bytes_round_trip_through_arena_allocations`. |
| nesting_recursion | covered: `edge_nested_scopes_reclaim_only_their_own_allocations` (three nested scopes, outer data intact) and `edge_deeply_nested_scopes_do_not_touch_the_heap` (40 nested scopes, allocation-free and fully rewound). |
| duplicate_missing_keys | N/A — no keyed collection is introduced; arena storage is a flat byte buffer addressed by opaque slice handles. |
| malformed_input | covered: `edge_invalid_alignment_is_refused_without_changing_the_cursor` and the oversized request in `edge_arena_exhaustion_is_a_catchable_runtime_error`; both assert clean `RuntimeError` results. |
| resource_limit | covered: `edge_arena_exhaustion_is_a_catchable_runtime_error`, `edge_separate_task_arenas_are_isolated`, `edge_allocations_do_not_use_the_global_heap`, and `edge_deeply_nested_scopes_do_not_touch_the_heap`. |

## Gates
| Gate | Result |
|---|---|
| cargo test (full suite, all targets — dispatcher gate) | 4206 passed, 0 failed (previous full run; dispatcher re-runs after this fix round) |
| cargo fmt --all -- --check | pass |
| cargo clippy --all-targets -- -D warnings | pass |
| cargo test --lib (targeted) | 909 passed, 0 failed |
| cargo test --test phase_159_fiber_arena_test (targeted) | 17 passed, 0 failed |
| RBOPS_PREFLIGHT=1 ../rbops/verify.sh "phase-159" | PREFLIGHT CLEAN |

## Invariants touched
- None. The change adds new runtime arena primitives and public re-exports; no existing language grammar, `Value` variant, error variant, or VM behaviour is modified.

## Known gaps / follow-ups
- The primitives are byte-oriented and are not yet wired into a Redblue language builtin or the fiber scheduler (which belongs to the later fiber scheduling phase); this phase supplies the bounded arena and scoped reset API that `rbos` and isolated tasks can build on.
- Alignment is supported up to `MAX_SUPPORTED_ALIGNMENT` (16 bytes); a larger request is a clean `RuntimeError`. Raising the ceiling later only requires raising that constant and the buffer's base alignment.
- The budget ceiling is 1 GiB per arena. That bound is what keeps an absurd request a clean error instead of an overcommit success; a host that genuinely needs a larger region should pool several arenas rather than lift the bound.
