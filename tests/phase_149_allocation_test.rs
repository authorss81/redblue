//! What the inline NaN-boxed value does and does not allocate.
//!
//! Phase 219 replaced the one-word heap handle with quiet-NaN-boxed inline
//! scalars (`pub struct Value(u64, PhantomData<Arc<CycleCell>>)`). A scalar is
//! stored directly in the word, so both *constructing* and *reading* one that
//! the compiler does not optimise away are allocation-free. Heap-backed values
//! (text, list, record, object, function) still allocate their shared node.
//!
//! These tests pin both the allocation-free construction/read and the heap
//! allocation of a container, so the documentation cannot drift back to the
//! superseded pointer-handle behaviour.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use redblue::{Value, ValueKind};

/// The two tests share one process-wide allocation counter, so they take turns.
/// The lock is acquired before either test constructs anything, which keeps one
/// test's setup out of the other's measured window.
static SERIAL: Mutex<()> = Mutex::new(());

/// Counts every allocation the test binary makes.
struct CountingAllocator;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static TRACK_THIS_THREAD: Cell<bool> = const { Cell::new(false) };
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if TRACK_THIS_THREAD.try_with(Cell::get).unwrap_or(false) {
            ALLOCATIONS.fetch_add(1, Ordering::SeqCst);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Reading and cloning an already-built scalar is allocation-free.
#[test]
fn edge_reading_a_scalar_does_not_allocate() {
    let _guard = SERIAL
        .lock()
        .expect("the allocation tests share one counter");
    // Build the scalars before the measurement.
    let number = Value::Number(42.0);
    let same = Value::Number(42.0);
    let flag = Value::YesNo(true);
    let nothing = Value::Nothing();

    // Warm up one-time runtime/TLS state before entering the zero-allocation window.
    let _ = (
        number.clone(),
        number == same,
        number.type_name(),
        flag.is_truthy(),
    );

    TRACK_THIS_THREAD.with(|flag| flag.set(true));
    let before = ALLOCATIONS.load(Ordering::SeqCst);

    let number_clone = number.clone();
    let flag_clone = flag.clone();
    let nothing_clone = nothing.clone();
    let equal = number == same;
    let named = number.type_name();
    let truthy = flag.is_truthy();
    let absent = nothing.is_truthy();
    let is_number = matches!(number.kind(), ValueKind::Number(_));

    let after = ALLOCATIONS.load(Ordering::SeqCst);
    TRACK_THIS_THREAD.with(|flag| flag.set(false));
    assert_eq!(
        after, before,
        "reading or cloning a scalar must not touch the allocator"
    );

    // Keep the measured reads alive so they are not optimized away.
    assert!(equal);
    assert_eq!(named, "number");
    assert!(truthy);
    assert!(!absent);
    assert!(is_number);
    assert_eq!(number_clone, number);
    assert_eq!(flag_clone, flag);
    assert_eq!(nothing_clone, nothing);
}

/// Constructing a scalar stores it inline in the eight-byte word, so it must
/// not allocate. A heap container does allocate its shared node, which proves
/// the counter is armed inside the same measurement window.
#[test]
fn edge_constructing_a_scalar_does_not_allocate_the_handle() {
    let _guard = SERIAL
        .lock()
        .expect("the allocation tests share one counter");
    TRACK_THIS_THREAD.with(|flag| flag.set(true));
    let before = ALLOCATIONS.load(Ordering::SeqCst);
    let number = Value::Number(1.0);
    let flag = Value::YesNo(true);
    let nothing = Value::Nothing();
    let after = ALLOCATIONS.load(Ordering::SeqCst);
    TRACK_THIS_THREAD.with(|flag| flag.set(false));

    assert_eq!(
        after, before,
        "inline NaN-boxed scalars must not allocate on construction"
    );
    assert_eq!(number.type_name(), "number");
    assert!(flag.is_truthy());
    assert_eq!(nothing.type_name(), "nothing");

    // `Vec::new()` performs no allocation, so the only allocation in this
    // window is the list value's shared `CycleCell` node. That pins the node
    // allocation itself instead of accidentally counting the `vec!` buffer.
    TRACK_THIS_THREAD.with(|flag| flag.set(true));
    let before_container = ALLOCATIONS.load(Ordering::SeqCst);
    let list = Value::list(Vec::new());
    let after_container = ALLOCATIONS.load(Ordering::SeqCst);
    TRACK_THIS_THREAD.with(|flag| flag.set(false));
    assert_eq!(
        after_container - before_container,
        1,
        "a heap-backed list allocates exactly its shared node (no input allocation confounds it)"
    );
    assert_eq!(list.type_name(), "list");
    assert!(
        list.heap_identity().is_some(),
        "a list value is backed by a heap node"
    );
}
