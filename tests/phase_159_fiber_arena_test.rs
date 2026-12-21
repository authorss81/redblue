//! Phase 159 — bounded per-fiber regional bump arenas.
//!
//! A fiber or isolated task gets a fixed byte budget and hands out short-lived
//! allocations by advancing one cursor. Leaving the task's scope rewinds the
//! cursor in O(1), whether the task returned or failed, and an allocation past
//! the budget is a catchable `RuntimeError`, never an abort.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe};

use redblue::{ArenaScope, Error, RegionArena, Span};

/// Counts this thread's global allocations while a measurement is active, so a
/// bump allocation can be shown to touch no heap memory at all.
struct CountingAllocator;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static COUNT: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        COUNTING.with(|counting| {
            if counting.get() {
                COUNT.with(|count| count.set(count.get() + 1));
            }
        });
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn count_allocations<T>(build: impl FnOnce() -> T) -> (T, usize) {
    COUNT.with(|count| count.set(0));
    COUNTING.with(|counting| counting.set(true));
    let value = build();
    COUNTING.with(|counting| counting.set(false));
    let count = COUNT.with(|count| count.get());
    (value, count)
}

fn runtime_message(error: Error) -> String {
    match error {
        Error::Runtime(message, _) => message,
        other => panic!("expected a RuntimeError, got {other:?}"),
    }
}

fn failing_task(arena: &mut RegionArena) -> Result<(), Error> {
    let mut scope = arena.scope();
    scope.alloc_bytes(Span::new(5, 1), b"short-lived", 1)?;
    assert!(scope.used() > 0);
    Err(Error::Runtime("task failed".to_string(), Span::new(5, 9)))
}

/// Opens `depth` nested scopes, allocating one byte in each, then lets every
/// scope drop as the recursion unwinds.
fn open_nested_scopes(scope: &mut ArenaScope<'_>, depth: usize) {
    if depth == 0 {
        return;
    }
    scope
        .alloc(Span::new(16, 1), 1, 1)
        .expect("the nested allocation fits");
    let mut inner = scope.scope();
    open_nested_scopes(&mut inner, depth - 1);
}

#[test]
fn edge_a_scope_reclaims_every_allocation_when_it_ends() {
    let mut arena = RegionArena::new(64 * 1024);
    assert_eq!(arena.capacity(), 64 * 1024);
    assert_eq!(arena.used(), 0);
    assert_eq!(arena.remaining(), 64 * 1024);
    assert_eq!(arena.allocations(), 0);

    let last_offset = {
        let mut scope = arena.scope();
        assert_eq!(scope.capacity(), 64 * 1024);
        let mut last = 0;
        for index in 0..4_096usize {
            let bytes = index.to_le_bytes();
            let slice = scope
                .alloc_bytes(Span::new(1, 1), &bytes, 8)
                .expect("the budget holds every allocation");
            assert_eq!(slice.offset() % 8, 0, "every slice must honour alignment");
            assert_eq!(
                scope.slice(Span::new(1, 1), slice).expect("live slice"),
                bytes
            );
            last = slice.offset();
        }
        assert!(scope.used() > 0, "the scope must have bumped the cursor");
        assert_eq!(scope.allocations(), 4_096);
        last
    };

    assert_eq!(
        arena.used(),
        0,
        "leaving the scope must rewind the cursor in O(1)"
    );
    assert_eq!(
        arena.allocations(),
        0,
        "no allocation may outlive its scope"
    );
    assert_eq!(
        arena.remaining(),
        arena.capacity(),
        "the whole budget is available again"
    );
    let mut next = arena.scope();
    let reused = next
        .alloc(Span::new(1, 1), 4, 8)
        .expect("the rewound arena can allocate again");
    assert_eq!(
        reused.offset(),
        0,
        "the first allocation after a rewind starts at the beginning again"
    );
    assert!(
        last_offset > 0,
        "the earlier allocations advanced the cursor"
    );
}

#[test]
fn edge_nested_scopes_reclaim_only_their_own_allocations() {
    let mut arena = RegionArena::new(256);
    let mut outer = arena.scope();
    let outer_slice = outer
        .alloc_bytes(Span::new(1, 1), b"outer", 1)
        .expect("the outer scope fits");

    let outer_used = outer.used();
    let outer_allocations = outer.allocations();
    {
        let mut middle = outer.scope();
        let middle_slice = middle
            .alloc_bytes(Span::new(1, 1), b"middle", 1)
            .expect("the middle scope fits");
        {
            let mut inner = middle.scope();
            let inner_slice = inner
                .alloc_bytes(Span::new(1, 1), b"inner", 1)
                .expect("the inner scope fits");
            assert_eq!(
                inner
                    .slice(Span::new(1, 1), inner_slice)
                    .expect("live inner"),
                b"inner"
            );
            assert_eq!(
                inner
                    .slice(Span::new(1, 1), middle_slice)
                    .expect("live middle"),
                b"middle"
            );
            assert_eq!(
                inner
                    .slice(Span::new(1, 1), outer_slice)
                    .expect("live outer"),
                b"outer"
            );
        }
        assert_eq!(
            middle.used(),
            middle_slice.offset() + middle_slice.len(),
            "the inner scope's bytes are reclaimed without touching the middle"
        );
        assert_eq!(
            middle
                .slice(Span::new(1, 1), middle_slice)
                .expect("middle survives inner exit"),
            b"middle"
        );
        assert_eq!(
            middle
                .slice(Span::new(1, 1), outer_slice)
                .expect("outer survives inner exit"),
            b"outer"
        );
        assert_eq!(middle.used(), outer_used + middle_slice.len());
    }
    assert_eq!(
        outer.used(),
        outer_used,
        "the middle scope's bytes are reclaimed without touching the outer"
    );
    assert_eq!(outer.allocations(), outer_allocations);
    assert_eq!(
        outer
            .slice(Span::new(1, 1), outer_slice)
            .expect("outer survives nested exit"),
        b"outer"
    );
    assert_eq!(outer.remaining(), 256 - outer_used);
}

#[test]
fn edge_arena_exhaustion_is_a_catchable_runtime_error() {
    let mut arena = RegionArena::new(16);
    let mut scope = arena.scope();
    scope
        .alloc_bytes(Span::new(3, 7), b"0123456789ab", 1)
        .expect("12 bytes fit in a 16 byte arena");
    let used_before = scope.used();

    let error = scope
        .alloc(Span::new(3, 7), 8, 1)
        .expect_err("8 more bytes exceed the remaining 4");
    match error {
        Error::Runtime(message, span) => {
            assert!(
                message.contains("arena") && message.contains("out of memory"),
                "the failure must name the arena budget, got `{message}`"
            );
            assert_eq!(span, Span::new(3, 7), "the call site must be preserved");
        }
        other => panic!("exhaustion must be a RuntimeError, got {other:?}"),
    }
    assert_eq!(
        scope.used(),
        used_before,
        "a refused allocation must leave the cursor untouched"
    );

    let oversized = scope
        .alloc(Span::new(4, 1), usize::MAX, 1)
        .expect_err("a size past usize must not overflow the budget arithmetic");
    assert!(
        runtime_message(oversized).contains("arena"),
        "the overflow refusal must still name the arena"
    );
    assert_eq!(scope.used(), used_before);

    let tail = scope
        .alloc_bytes(Span::new(4, 2), b"tail", 1)
        .expect("a smaller allocation still fits after the refusal");
    assert_eq!(
        scope.slice(Span::new(1, 1), tail).expect("live tail"),
        b"tail"
    );
}

#[test]
fn edge_zero_size_and_zero_capacity_are_clean_boundaries() {
    let mut empty = RegionArena::new(0);
    let mut empty_scope = empty.scope();
    let zero = empty_scope
        .alloc(Span::new(1, 1), 0, 1)
        .expect("a zero-byte allocation needs no budget");
    assert!(zero.is_empty());
    assert_eq!(zero.len(), 0);
    assert_eq!(empty_scope.used(), 0);
    assert_eq!(
        empty_scope
            .slice(Span::new(1, 1), zero)
            .expect("a zero-byte slice is readable"),
        b""
    );

    let error = empty_scope
        .alloc(Span::new(1, 2), 1, 1)
        .expect_err("one byte cannot fit in a zero-capacity arena");
    assert!(
        runtime_message(error).contains("arena"),
        "zero capacity must refuse cleanly as a RuntimeError"
    );

    let mut arena = RegionArena::new(8);
    let mut scope = arena.scope();
    let first = scope
        .alloc_bytes(Span::new(1, 1), b"abc", 1)
        .expect("three bytes fit");
    let zero_again = scope
        .alloc(Span::new(1, 2), 0, 4)
        .expect("a zero-byte allocation is always allowed");
    assert_eq!(
        zero_again.offset(),
        scope.used(),
        "a zero-byte allocation must not move the cursor"
    );
    assert_eq!(scope.used(), 3);
    assert_eq!(
        scope.slice(Span::new(1, 1), first).expect("live first"),
        b"abc"
    );
}

#[test]
fn edge_invalid_alignment_is_refused_without_changing_the_cursor() {
    let mut arena = RegionArena::new(64);
    let mut scope = arena.scope();
    scope
        .alloc_bytes(Span::new(2, 1), b"abc", 1)
        .expect("seed the cursor at three");
    let used_before = scope.used();

    for alignment in [0usize, 3, 6, 12] {
        let error = scope
            .alloc(Span::new(2, 2), 4, alignment)
            .expect_err("a non-power-of-two alignment must be refused");
        let message = runtime_message(error);
        assert!(
            message.contains("alignment") && message.contains("power of two"),
            "alignment {alignment} must be named as invalid, got `{message}`"
        );
        assert_eq!(
            scope.used(),
            used_before,
            "a refused alignment must not advance the cursor"
        );
    }

    let aligned = scope
        .alloc(Span::new(2, 3), 4, 8)
        .expect("a valid alignment pads the cursor");
    assert_eq!(aligned.offset(), 8, "three bytes pad up to the next 8");
    assert_eq!(aligned.len(), 4);
    assert_eq!(
        scope.slice(Span::new(1, 1), aligned).expect("live aligned"),
        [0, 0, 0, 0]
    );
}

#[test]
fn edge_allocated_ranges_are_address_aligned() {
    let mut arena = RegionArena::new(1024);
    let mut scope = arena.scope();
    // Seed an odd cursor so every following allocation has to pad its offset.
    scope
        .alloc_bytes(Span::new(15, 1), b"x", 1)
        .expect("the seeding byte fits");

    for alignment in [1usize, 2, 4, 8, 16] {
        let slice = scope
            .alloc(Span::new(15, 2), 8, alignment)
            .expect("a supported alignment fits");
        let address = scope
            .slice(Span::new(15, 3), slice)
            .expect("live aligned slice")
            .as_ptr() as usize;
        assert_eq!(
            address % alignment,
            0,
            "alignment {alignment} must hold for the address, not just the offset"
        );
        assert_eq!(slice.offset() % alignment, 0);
    }

    let used_before = scope.used();
    let unsupported = scope
        .alloc(
            Span::new(15, 4),
            8,
            RegionArena::MAX_SUPPORTED_ALIGNMENT * 2,
        )
        .expect_err("an alignment past the supported maximum must be refused");
    let message = runtime_message(unsupported);
    assert!(
        message.contains("alignment") && message.contains("maximum supported"),
        "an unsupported alignment must name the ceiling, got `{message}`"
    );
    assert_eq!(
        scope.used(),
        used_before,
        "a refused alignment must leave the cursor untouched"
    );
}

#[test]
fn edge_a_failed_task_unwinds_and_rewinds_its_scope() {
    let mut arena = RegionArena::new(128);

    let failure = failing_task(&mut arena);

    assert!(failure.is_err(), "the task must report its failure");
    assert_eq!(
        arena.used(),
        0,
        "returning an error must unwind the scope and reclaim its bytes"
    );
    assert_eq!(arena.allocations(), 0);

    let panicked = catch_unwind(AssertUnwindSafe(|| {
        let mut scope = arena.scope();
        scope
            .alloc_bytes(Span::new(6, 1), b"panicking task", 1)
            .expect("the panicking task allocation fits");
        panic!("task panicked");
    }));
    assert!(panicked.is_err(), "the task panicked as expected");
    assert_eq!(
        arena.used(),
        0,
        "a panicking task must also rewind its scope while unwinding"
    );
    assert_eq!(arena.allocations(), 0);
}

#[test]
fn edge_slices_from_a_rewound_scope_are_refused_cleanly() {
    let mut arena = RegionArena::new(64);
    let stale = {
        let mut scope = arena.scope();
        scope
            .alloc_bytes(Span::new(1, 1), b"gone", 1)
            .expect("the inner allocation fits")
    };
    assert_eq!(arena.used(), 0);
    let error = arena
        .slice(Span::new(1, 1), stale)
        .expect_err("a slice from a rewound scope must not be readable");
    assert!(
        runtime_message(error).contains("arena"),
        "a stale slice must be a clean arena RuntimeError"
    );

    let fresh = arena
        .alloc_bytes(Span::new(1, 2), b"live", 1)
        .expect("the arena is usable again");
    assert_eq!(
        fresh.offset(),
        stale.offset(),
        "the reused allocation must land on the reclaimed bytes for this to be the hazard"
    );
    assert_ne!(
        fresh.generation(),
        stale.generation(),
        "a reused offset must be stamped with a new generation"
    );
    assert_eq!(
        arena.slice(Span::new(1, 1), fresh).expect("live slice"),
        b"live"
    );
    let reused = arena
        .slice(Span::new(1, 3), stale)
        .expect_err("a stale handle must stay refused once its bytes are reissued");
    match reused {
        Error::Runtime(message, span) => {
            assert!(
                message.contains("arena"),
                "reuse must still be a clean arena RuntimeError, got `{message}`"
            );
            assert_eq!(
                span,
                Span::new(1, 3),
                "a stale handle must report the caller's call site"
            );
        }
        other => panic!("reuse of a reclaimed slice must be a RuntimeError, got {other:?}"),
    }
}

#[test]
fn edge_handles_stay_stale_after_their_bytes_are_reused() {
    // A handle is stale because its region ended, not because its offset is
    // outside the cursor: a later allocation can be handed the very same bytes.
    let mut arena = RegionArena::new(64);
    let old = arena
        .alloc_bytes(Span::new(11, 1), b"old!", 1)
        .expect("the first allocation fits");
    arena.reset();
    let new = arena
        .alloc_bytes(Span::new(11, 2), b"new!", 1)
        .expect("the reset arena allocates again");
    assert_eq!(new.offset(), old.offset(), "reset reissues offset zero");
    assert_eq!(
        arena.slice(Span::new(11, 1), new).expect("live new"),
        b"new!"
    );
    assert!(
        arena.slice(Span::new(11, 2), old).is_err(),
        "a handle from before the reset must not read the reused bytes"
    );

    // The same hazard one level in: the middle scope's bytes are reclaimed and
    // immediately reused by the outer scope that outlives it.
    let mut arena = RegionArena::new(64);
    let mut outer = arena.scope();
    let outer_slice = outer
        .alloc_bytes(Span::new(12, 1), b"outer", 1)
        .expect("the outer allocation fits");
    let middle_slice = {
        let mut middle = outer.scope();
        middle
            .alloc_bytes(Span::new(12, 2), b"middle", 1)
            .expect("the middle allocation fits")
    };
    let reused = outer
        .alloc_bytes(Span::new(12, 3), b"reused", 1)
        .expect("the outer scope reuses the reclaimed bytes");
    assert_eq!(reused.offset(), middle_slice.offset());
    assert_eq!(
        outer.slice(Span::new(12, 3), reused).expect("live reused"),
        b"reused"
    );
    assert!(
        outer.slice(Span::new(12, 2), middle_slice).is_err(),
        "a handle from the rewound middle scope must not read the outer's reuse"
    );
    assert_eq!(
        outer
            .slice(Span::new(12, 1), outer_slice)
            .expect("live outer"),
        b"outer",
        "an inner scope's rewind must not retire an outer scope's handles"
    );
}

#[test]
fn edge_unicode_bytes_round_trip_through_arena_allocations() {
    let mut arena = RegionArena::new(256);
    let texts = ["héllo", "日本語", "🙂🚀", "مرحبا", ""];
    let mut slices = Vec::new();
    {
        let mut scope = arena.scope();
        for text in texts {
            let slice = scope
                .alloc_bytes(Span::new(7, 1), text.as_bytes(), 1)
                .expect("the unicode bytes fit");
            slices.push((slice, text));
        }
        for (slice, text) in &slices {
            assert_eq!(
                scope
                    .slice(Span::new(1, 1), *slice)
                    .expect("live unicode slice"),
                text.as_bytes(),
                "`{text}` must round-trip byte for byte"
            );
        }
    }
    assert_eq!(arena.used(), 0);
    for (slice, _) in slices {
        assert!(
            arena.slice(Span::new(1, 1), slice).is_err(),
            "rewound unicode slices must not be readable"
        );
    }
}

#[test]
fn edge_separate_task_arenas_are_isolated() {
    let mut first = RegionArena::new(32);
    let mut second = RegionArena::new(32);

    let mut first_scope = first.scope();
    let fill = first_scope
        .alloc_bytes(Span::new(8, 1), &[b'a'; 32], 1)
        .expect("the first arena holds exactly its budget");
    assert_eq!(first_scope.remaining(), 0);
    assert!(
        first_scope.alloc(Span::new(8, 2), 1, 1).is_err(),
        "the first arena is exhausted"
    );

    let mut second_scope = second.scope();
    assert_eq!(
        second_scope.remaining(),
        32,
        "exhausting one task arena must not touch another"
    );
    let own = second_scope
        .alloc_bytes(Span::new(8, 3), b"second", 1)
        .expect("the second arena still has its own budget");
    assert_eq!(
        second_scope
            .slice(Span::new(1, 1), own)
            .expect("live second"),
        b"second"
    );
    assert_eq!(
        first_scope
            .slice(Span::new(1, 1), fill)
            .expect("live first"),
        vec![b'a'; 32]
    );
}

#[test]
fn edge_a_handle_from_one_arena_is_refused_by_another() {
    // Two fresh arenas share the same starting generation and offsets, so a
    // generation-and-bounds check alone would let one arena's handle read the
    // other's bytes. The arena identity must reject it outright.
    let mut first = RegionArena::new(16);
    let mut second = RegionArena::new(16);
    let borrowed = first
        .alloc_bytes(Span::new(13, 1), b"first", 1)
        .expect("the first arena allocates");
    let own = second
        .alloc_bytes(Span::new(13, 2), b"other", 1)
        .expect("the second arena allocates");
    assert_eq!(
        borrowed.offset(),
        own.offset(),
        "the two arenas start at the same offset"
    );
    assert_eq!(
        borrowed.generation(),
        own.generation(),
        "fresh arenas share generation zero, so only arena identity distinguishes them"
    );

    let read_error = second
        .slice(Span::new(13, 3), borrowed)
        .expect_err("a handle from another arena must not be readable");
    match read_error {
        Error::Runtime(message, span) => {
            assert!(
                message.contains("different arena"),
                "cross-arena refusal must name the foreign arena, got `{message}`"
            );
            assert_eq!(span, Span::new(13, 3));
        }
        other => panic!("cross-arena refusal must be a RuntimeError, got {other:?}"),
    }
    let write_error = second
        .slice_mut(Span::new(13, 4), borrowed)
        .expect_err("a handle from another arena must not be mutable");
    match write_error {
        Error::Runtime(message, span) => {
            assert!(
                message.contains("different arena"),
                "cross-arena mutation must name the foreign arena, got `{message}`"
            );
            assert_eq!(span, Span::new(13, 4));
        }
        other => panic!("cross-arena mutation must be a RuntimeError, got {other:?}"),
    }
    assert_eq!(
        second.slice(Span::new(1, 1), own).expect("live own"),
        b"other",
        "refusing the foreign handle must leave the second arena untouched"
    );
    assert_eq!(
        first
            .slice(Span::new(1, 1), borrowed)
            .expect("live borrowed"),
        b"first",
        "the handle remains valid in its own arena"
    );
}

#[test]
fn edge_reset_reclaims_the_whole_arena_and_refuses_old_slices() {
    let mut arena = RegionArena::new(64);
    let first = arena
        .alloc_bytes(Span::new(10, 1), b"first", 1)
        .expect("the first allocation fits");
    let second = arena
        .alloc(Span::new(10, 2), 16, 8)
        .expect("a directly requested aligned allocation fits");
    assert_eq!(second.offset(), 8);
    assert_eq!(arena.used(), 24);
    assert_eq!(arena.allocations(), 2);
    assert_eq!(
        arena.slice(Span::new(1, 1), second).expect("live second"),
        [0; 16]
    );

    arena.reset();
    assert_eq!(arena.used(), 0, "reset must reclaim the whole region");
    assert_eq!(arena.allocations(), 0);
    assert_eq!(arena.remaining(), arena.capacity());
    for old in [first, second] {
        assert!(
            arena.slice(Span::new(1, 1), old).is_err(),
            "a slice from before the reset must be refused cleanly"
        );
    }

    let reused = arena
        .alloc_bytes(Span::new(10, 3), b"again", 1)
        .expect("the reset arena can allocate again");
    assert_eq!(reused.offset(), 0, "reset makes the first byte reusable");
    assert_eq!(
        arena.slice(Span::new(1, 1), reused).expect("live reused"),
        b"again"
    );
}

#[test]
fn edge_slice_mut_writes_through_and_refuses_stale_handles_with_span() {
    let mut arena = RegionArena::new(64);
    let stale = {
        let mut scope = arena.scope();
        let slice = scope
            .alloc_bytes(Span::new(14, 1), b"hello", 1)
            .expect("the initial slice fits");
        assert_eq!(slice.len(), 5);
        let debug = format!("{slice:?}");
        assert!(
            debug.starts_with("ArenaSlice {") && !debug.contains("arena:"),
            "Debug must be deterministic and omit the internal arena id, got `{debug}`"
        );
        let live = scope
            .slice_mut(Span::new(14, 2), slice)
            .expect("a live slice is mutable through its scope");
        assert_eq!(&*live, b"hello");
        live.copy_from_slice(b"world");
        assert_eq!(
            scope
                .slice(Span::new(14, 3), slice)
                .expect("the written slice is still readable"),
            b"world",
            "bytes written through slice_mut must be observed by a later slice"
        );
        slice
    };

    let rewound = arena
        .slice_mut(Span::new(14, 4), stale)
        .expect_err("a handle from a rewound scope must not be mutable");
    match rewound {
        Error::Runtime(message, span) => {
            assert!(
                message.contains("arena") && message.contains("stale"),
                "a rewound handle must be refused as a stale arena slice, got `{message}`"
            );
            assert_eq!(
                span,
                Span::new(14, 4),
                "slice_mut must report the caller's span"
            );
        }
        other => panic!("rewound slice_mut must be a RuntimeError, got {other:?}"),
    }

    let live = arena
        .alloc_bytes(Span::new(14, 5), b"live", 1)
        .expect("the arena is reusable after the scope");
    arena
        .slice_mut(Span::new(14, 6), live)
        .expect("the live handle is mutable directly on the arena")
        .copy_from_slice(b"LIVE");
    assert_eq!(
        arena.slice(Span::new(14, 7), live).expect("live slice"),
        b"LIVE"
    );

    arena.reset();
    let reset = arena
        .slice_mut(Span::new(14, 8), live)
        .expect_err("a handle from before reset must not be mutable");
    match reset {
        Error::Runtime(message, span) => {
            assert!(
                message.contains("arena") && message.contains("stale"),
                "a reset handle must be refused as a stale arena slice, got `{message}`"
            );
            assert_eq!(
                span,
                Span::new(14, 8),
                "slice_mut after reset must report the caller's span"
            );
        }
        other => panic!("reset slice_mut must be a RuntimeError, got {other:?}"),
    }
}

#[test]
fn edge_arena_unaddressable_capacity_is_a_clean_error() {
    let too_large = RegionArena::MAX_CAPACITY + 1;
    let error = match RegionArena::try_new(too_large) {
        Ok(_) => panic!("a capacity past isize::MAX must not be accepted"),
        Err(error) => error,
    };
    let message = runtime_message(error);
    assert!(
        message.contains("arena") && message.contains("capacity"),
        "unaddressable capacity must name the arena budget, got `{message}`"
    );

    let maximum = match RegionArena::try_new(usize::MAX) {
        Ok(_) => panic!("usize::MAX cannot be an arena capacity"),
        Err(error) => error,
    };
    assert!(
        runtime_message(maximum).contains("capacity"),
        "usize::MAX must be refused cleanly"
    );

    let exact = RegionArena::try_new(64).expect("a small capacity reserves cleanly");
    assert_eq!(exact.capacity(), 64);
}

#[test]
fn edge_deeply_nested_scopes_do_not_touch_the_heap() {
    let mut arena = RegionArena::new(64 * 1024);
    let (_, allocations) = count_allocations(|| {
        let mut outer = arena.scope();
        open_nested_scopes(&mut outer, 40);
    });
    assert_eq!(
        allocations, 0,
        "nesting past the old 32-scope reservation must not reintroduce heap traffic"
    );
    assert_eq!(arena.used(), 0, "every nested scope must rewind on exit");
    assert_eq!(arena.allocations(), 0);
}

#[test]
fn edge_allocations_do_not_use_the_global_heap() {
    let mut arena = RegionArena::new(64 * 1024);
    let (_, allocations) = count_allocations(|| {
        let mut scope = arena.scope();
        for index in 0..1_000usize {
            let slice = scope
                .alloc(Span::new(9, 1), 8, 8)
                .expect("the preallocated budget fits 1,000 slices");
            scope
                .slice_mut(Span::new(1, 1), slice)
                .expect("live slice")
                .copy_from_slice(&(index as u64).to_le_bytes());
        }
    });
    assert_eq!(
        allocations, 0,
        "bump allocation must advance the cursor without touching the heap"
    );
    assert_eq!(arena.used(), 0);
}
