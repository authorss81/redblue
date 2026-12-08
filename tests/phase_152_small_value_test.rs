//! Small-value inlining: short text and short lists avoid the second heap
//! allocation, while equality, UTF-8 slicing, ordering and copy-on-write stay
//! exactly as they were for heap-backed values.
//!
//! The allocation counter is thread-local, so parallel tests cannot pollute a
//! measured window the way a process-wide counter would.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

use redblue::{Value, ValueKind, SMALL_LIST_CAPACITY, SMALL_STRING_CAPACITY};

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

/// Runs `build` with this thread's allocations counted.
fn count_allocations<T>(build: impl FnOnce() -> T) -> (T, usize) {
    COUNT.with(|count| count.set(0));
    COUNTING.with(|counting| counting.set(true));
    let value = build();
    COUNTING.with(|counting| counting.set(false));
    let count = COUNT.with(|count| count.get());
    (value, count)
}

fn text_of(value: Value) -> redblue::SmallString {
    match value.into_kind() {
        ValueKind::Text(text) => text,
        other => panic!("expected text, got {other:?}"),
    }
}

fn list_of(value: Value) -> redblue::SmallList {
    match value.into_kind() {
        ValueKind::List(items) => items,
        other => panic!("expected a list, got {other:?}"),
    }
}

#[test]
fn edge_value_kind_keeps_the_pre_phase_footprint() {
    // A value is always one machine word, whatever the pointer width.
    assert_eq!(std::mem::size_of::<Value>(), std::mem::size_of::<usize>());
    // The inline text payload is the full 24-byte slot on every target.
    assert_eq!(
        std::mem::size_of::<redblue::SmallString>(),
        SMALL_STRING_CAPACITY
    );

    // The exact `ValueKind` footprint is a 64-bit invariant: the pre-phase size
    // is 32 bytes there because the widest payload is the 24-byte inline slot.
    // On a 32-bit target `[Value; 2]` is smaller, so pin the exact numbers only
    // where they apply rather than failing correct code elsewhere.
    #[cfg(target_pointer_width = "64")]
    {
        // The inline payloads share a 24-byte slot, so a scalar value is no
        // larger than it was before this phase. Growing `ValueKind` would tax
        // every number, `yes` and `nothing` allocation to make short lists
        // cheaper.
        assert_eq!(std::mem::size_of::<ValueKind>(), 32);
        assert_eq!(std::mem::size_of::<Value>(), 8);
        assert_eq!(std::mem::size_of::<redblue::SmallList>(), 24);
    }
}

#[test]
fn edge_inline_list_identity_is_keyed_on_the_owning_value_kind() {
    // An inline list has no allocation of its own, so its identity is the
    // owning `ValueKind` allocation. Copying the `Value` handle keeps that
    // allocation alive, so both handles must report the same identity.
    let first = Value::list(vec![Value::Number(1.0), Value::Number(2.0)]);
    let shared = first.clone();
    let ValueKind::List(first_items) = first.kind() else {
        panic!("Value::list builds a list");
    };
    let ValueKind::List(shared_items) = shared.kind() else {
        panic!("a cloned Value still holds a list");
    };
    assert_eq!(
        first_items.identity(first.kind()),
        shared_items.identity(shared.kind())
    );

    // A separate value with the same items is a different allocation and must
    // not collide, or cycle detection would skip an unrelated list.
    let other = Value::list(vec![Value::Number(1.0), Value::Number(2.0)]);
    let ValueKind::List(other_items) = other.kind() else {
        panic!("Value::list builds a list");
    };
    assert_ne!(
        first_items.identity(first.kind()),
        other_items.identity(other.kind())
    );
}

#[test]
fn edge_small_string_boundary_23_24_25_bytes() {
    for length in [0usize, 23, SMALL_STRING_CAPACITY, SMALL_STRING_CAPACITY + 1] {
        let source = "a".repeat(length);
        let text = text_of(Value::Text(source.as_str()));
        assert_eq!(text.as_str(), source);
        assert_eq!(text.len(), length);
        assert_eq!(text.is_inline(), length <= SMALL_STRING_CAPACITY);
        assert_eq!(text, source);
        // A short and a long spelling of the same bytes compare equal.
        assert_eq!(text, text_of(Value::Text(source.clone())));
    }
}

#[test]
fn edge_small_string_multibyte_emoji_keeps_utf8_boundaries() {
    // Six four-byte emoji fit exactly in 24 bytes; a seventh spills.
    let inline_source = "\u{1F600}".repeat(6);
    let heap_source = "\u{1F600}".repeat(7);
    assert_eq!(inline_source.len(), SMALL_STRING_CAPACITY);
    assert_eq!(heap_source.len(), SMALL_STRING_CAPACITY + 4);

    let inline = text_of(Value::Text(inline_source.as_str()));
    let heap = text_of(Value::Text(heap_source.as_str()));
    assert!(inline.is_inline());
    assert!(!heap.is_inline());
    assert_eq!(inline.chars().count(), 6);
    assert_eq!(heap.chars().count(), 7);
    assert_eq!(&inline.as_str()[..4], "\u{1F600}");
    assert_eq!(&heap.as_str()[..4], "\u{1F600}");
    assert_eq!(inline.to_string(), inline_source);
    assert_eq!(heap.to_string(), heap_source);

    // CJK text is three bytes per character; eight fit, nine spill.
    let cjk_inline = "漢".repeat(8);
    let cjk_heap = "漢".repeat(9);
    assert!(text_of(Value::Text(cjk_inline.as_str())).is_inline());
    assert!(!text_of(Value::Text(cjk_heap.as_str())).is_inline());
}

#[test]
fn edge_small_list_boundary_and_spill_preserve_order() {
    for length in [0usize, 1, SMALL_LIST_CAPACITY, SMALL_LIST_CAPACITY + 1, 9] {
        let items = (0..length)
            .map(|n| Value::Number(n as f64))
            .collect::<Vec<_>>();
        let list = list_of(Value::list(items));
        assert_eq!(list.len(), length);
        assert_eq!(list.is_inline(), length <= SMALL_LIST_CAPACITY);
        assert_eq!(
            list.iter().map(|v| v.to_string()).collect::<Vec<_>>(),
            (0..length).map(|n| n.to_string()).collect::<Vec<_>>()
        );
    }

    // Pushing across the inline capacity must keep every item in order.
    let mut list = list_of(Value::list(
        (0..SMALL_LIST_CAPACITY)
            .map(|n| Value::Number(n as f64))
            .collect(),
    ));
    assert!(list.is_inline());
    list.push(Value::Number(SMALL_LIST_CAPACITY as f64));
    assert!(!list.is_inline());
    assert_eq!(list.len(), SMALL_LIST_CAPACITY + 1);
    for (index, value) in list.iter().enumerate() {
        assert_eq!(value, &Value::Number(index as f64));
    }
}

#[test]
fn edge_shared_mutation_isolation_inline_and_heap() {
    // Inline: a clone must not see an append made through the original.
    let mut inline = Value::list(vec![Value::Number(1.0), Value::Number(2.0)]);
    let inline_copy = inline.clone();
    assert!(inline.append(Value::Number(3.0)));
    assert_eq!(list_of(inline).len(), 3);
    assert_eq!(list_of(inline_copy).len(), 2);

    // Heap: the copy-on-write rule still isolates a shared backing `Vec`.
    let heap_len = SMALL_LIST_CAPACITY + 3;
    let mut heap = Value::list((0..heap_len).map(|n| Value::Number(n as f64)).collect());
    let heap_copy = heap.clone();
    assert!(!list_of(heap.clone()).is_inline());
    assert!(heap.append(Value::Number(999.0)));
    assert_eq!(list_of(heap).len(), heap_len + 1);
    assert_eq!(list_of(heap_copy).len(), heap_len);
}

#[test]
fn edge_short_text_construction_skips_the_string_buffer_allocation() {
    // Warm any lazy state before measuring.
    let _ = Value::list(vec![Value::Number(0.0)]);

    let (inline, inline_allocations) = count_allocations(|| Value::Text("redblue"));
    assert_eq!(
        inline_allocations, 1,
        "an inline string should allocate only its ValueKind handle"
    );
    assert!(text_of(inline).is_inline());

    let (long, long_allocations) =
        count_allocations(|| Value::Text("0123456789012345678901234567890"));
    assert_eq!(
        long_allocations, 2,
        "a long literal copies into a heap string plus its ValueKind handle"
    );
    assert!(!text_of(long).is_inline());
}

#[test]
fn edge_small_list_construction_skips_the_storage_allocation() {
    // Run the measurements on a fresh thread so no earlier test on this thread
    // has already promoted the cycle registry. The cold inline construction is
    // measured first, with no warm-up: the first cycle-capable value is staged
    // in the collector's allocation-free single slot, so it must still pay only
    // its ValueKind handle and never the full registry.
    let (pre_phase_payload, inline_allocations, inline_is_inline, heap_allocations, heap_is_inline) =
        std::thread::spawn(|| {
            // The item handles already exist on the VM stack when `BuildList`
            // runs, so keep them in a stack array and build the list itself
            // inside the measured window through `SmallList::from_values`, the
            // iterator path the VM uses.
            let inline_items = [Value::Number(0.0), Value::Number(1.0)];

            // The pre-phase storage for the same items was a `Vec` buffer plus
            // its shared handle. Anchor the assertion to that baseline: the
            // inline path avoids both allocations, leaving only the common
            // ValueKind handle.
            let (_, pre_phase_payload) = count_allocations(|| {
                let items = inline_items.to_vec();
                Arc::new(items)
            });

            let (inline, inline_allocations) =
                count_allocations(|| Value::List(redblue::SmallList::from_values(inline_items)));
            let inline_is_inline = list_of(inline).is_inline();

            // The next cycle-capable value promotes the staged first node into
            // the full per-thread registry. That one-time cost is outside the
            // measured windows and is pinned by the cycle-collector tests.
            let _ = Value::list(vec![Value::Number(0.0)]);

            let heap_items = [Value::Number(0.0), Value::Number(1.0), Value::Number(2.0)];
            let (heap, heap_allocations) =
                count_allocations(|| Value::List(redblue::SmallList::from_values(heap_items)));
            let heap_is_inline = list_of(heap).is_inline();

            (
                pre_phase_payload,
                inline_allocations,
                inline_is_inline,
                heap_allocations,
                heap_is_inline,
            )
        })
        .join()
        .expect("the allocation probe thread should finish");

    assert_eq!(
        pre_phase_payload, 2,
        "pre-phase list storage allocated a Vec buffer and a shared handle"
    );
    assert_eq!(
        inline_allocations, 1,
        "an inline list should allocate only its ValueKind handle"
    );
    assert!(inline_is_inline);
    assert_eq!(
        inline_allocations + pre_phase_payload,
        3,
        "the inline path removes both pre-phase storage allocations"
    );
    assert_eq!(
        heap_allocations, 3,
        "a heap-backed literal allocates its Vec buffer, its shared handle and its ValueKind handle"
    );
    assert!(!heap_is_inline);
}

#[test]
fn edge_indexing_an_inline_list_out_of_bounds_is_a_clean_error() {
    // A tiny inline list still rejects an index that names no element rather
    // than panicking or answering `nothing`.
    let error = redblue::run_source_value("set xs to [1, 2]\nxs[2]\n")
        .expect_err("index 2 of a two-item list must fail");
    match error {
        redblue::Error::Runtime(message, span) => {
            assert!(message.contains("out of bounds"), "message: {message}");
            assert!(span.is_known());
        }
        other => panic!("expected a Runtime error, got {other:?}"),
    }
}

#[test]
fn edge_small_string_push_and_concat_spill_at_25_bytes() {
    let mut text = redblue::SmallString::new();
    assert!(text.is_empty());
    text.push_str("abc");
    assert!(text.is_inline());
    assert_eq!(text.as_str(), "abc");

    let filler = "d".repeat(SMALL_STRING_CAPACITY - 3);
    text.push_str(&filler);
    assert_eq!(text.len(), SMALL_STRING_CAPACITY);
    assert!(text.is_inline());

    text.push_str("e");
    assert_eq!(text.len(), SMALL_STRING_CAPACITY + 1);
    assert!(!text.is_inline());
    assert_eq!(text.as_str(), format!("abc{filler}e"));

    let short = redblue::SmallString::concat("abc", "def");
    assert!(short.is_inline());
    assert_eq!(short.as_str(), "abcdef");

    let left = "a".repeat(20);
    let right = "b".repeat(10);
    let long = redblue::SmallString::concat(&left, &right);
    assert!(!long.is_inline());
    assert_eq!(long.as_str(), format!("{left}{right}"));
}

#[test]
fn edge_small_list_push_pop_round_trip_across_boundary() {
    let mut list = redblue::SmallList::new(Vec::new());
    assert!(list.is_empty());
    list.push(Value::Number(1.0));
    list.push(Value::Number(2.0));
    assert!(list.is_inline());
    assert_eq!(list.len(), 2);

    list.push(Value::Number(3.0));
    assert!(!list.is_inline());
    assert_eq!(
        list.to_vec(),
        vec![Value::Number(1.0), Value::Number(2.0), Value::Number(3.0)]
    );

    assert_eq!(list.pop_last(), Some(Value::Number(3.0)));
    assert_eq!(list.pop_last(), Some(Value::Number(2.0)));
    assert_eq!(list.pop_last(), Some(Value::Number(1.0)));
    assert_eq!(list.pop_last(), None);
    assert!(list.is_empty());
}
