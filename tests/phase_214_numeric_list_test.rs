//! Phase 214: unboxed numeric lists, in-place growth and allocation discipline.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use redblue::bytecode::vm::BytecodeVm;
use redblue::{Error, Value, ValueKind};

struct CountingAllocator;

static ALLOCATED_BYTES: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static TRACK_THIS_THREAD: Cell<bool> = const { Cell::new(false) };
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if TRACK_THIS_THREAD.try_with(Cell::get).unwrap_or(false) {
            ALLOCATED_BYTES.fetch_add(layout.size(), Ordering::SeqCst);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if TRACK_THIS_THREAD.try_with(Cell::get).unwrap_or(false) && new_size > layout.size() {
            ALLOCATED_BYTES.fetch_add(new_size - layout.size(), Ordering::SeqCst);
        }
        unsafe { System.realloc(pointer, layout, new_size) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn parse(source: &str) -> redblue::parser::Program {
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    redblue::parser::parse(tokens).expect("source should parse")
}

fn measure_bytes<T>(f: impl FnOnce() -> T) -> (T, usize) {
    TRACK_THIS_THREAD.with(|track| track.set(true));
    let before = ALLOCATED_BYTES.load(Ordering::SeqCst);
    let result = f();
    let after = ALLOCATED_BYTES.load(Ordering::SeqCst);
    TRACK_THIS_THREAD.with(|track| track.set(false));
    (result, after - before)
}

#[track_caller]
fn tree_walk(source: &str) -> Result<Value, Error> {
    redblue::Vm::new().run(&parse(source))
}

#[track_caller]
fn bytecode(source: &str) -> Result<Value, Error> {
    let chunk = redblue::compile_source(source).expect("source should compile");
    BytecodeVm::new().run(&chunk)
}

/// Runs `source` on both engines, asserts they agree, and returns the value.
#[track_caller]
fn both(source: &str) -> Value {
    let walked = tree_walk(source).unwrap_or_else(|error| panic!("tree-walker failed: {error}"));
    let compiled = bytecode(source).unwrap_or_else(|error| panic!("bytecode VM failed: {error}"));
    assert_eq!(
        compiled, walked,
        "the two engines disagree about `{source}`:\n  tree-walker: {walked}\n  bytecode:    {compiled}"
    );
    walked
}

#[track_caller]
fn both_refuse(source: &str) -> String {
    let walked = tree_walk(source)
        .err()
        .unwrap_or_else(|| panic!("tree-walker accepted `{source}`"));
    let compiled = bytecode(source)
        .err()
        .unwrap_or_else(|| panic!("bytecode VM accepted `{source}`"));
    assert_eq!(
        walked.to_string(),
        compiled.to_string(),
        "the engines refused `{source}` differently"
    );
    walked.to_string()
}

fn number_bits(value: Value) -> u64 {
    match value.kind() {
        ValueKind::Number(number) => number.to_bits(),
        other => panic!("expected a number, got {}", other.type_name()),
    }
}

#[test]
fn edge_numeric_push_loop_avoids_quadratic_allocation_bytes() {
    let program = parse(
        "set items to []\n\
         set i to 0\n\
         while i < 4000\n\
             set items to push(items, i)\n\
             set i to i + 1\n\
         end\n\
         length(items)\n",
    );
    let (result, bytes) = measure_bytes(|| redblue::Vm::new().run(&program));
    let value = result.expect("the numeric push loop should run");
    assert_eq!(
        value,
        Value::Number(4000.0),
        "the numeric push loop built the wrong list length"
    );
    assert!(
        bytes < 6 * 1024 * 1024,
        "building 4000 numeric items allocated {bytes} bytes, which is quadratic copy churn"
    );
}

#[test]
fn edge_numeric_lists_are_unboxed_and_consistent_on_both_engines() {
    let source = "set items to []\n\
                  set i to 0\n\
                  while i < 250\n\
                      set items to push(items, i)\n\
                      set i to i + 1\n\
                  end\n\
                  set total to 0\n\
                  for each v in items\n\
                      set total to total + v\n\
                  end\n\
                  [items, total]\n";
    let value = both(source);
    let ValueKind::List(pair) = value.kind() else {
        panic!("expected the result to be a pair");
    };
    assert_eq!(pair.len(), 2, "expected the list and the sum");
    let items = pair
        .value_at(0)
        .expect("the pair should hold the numeric list");
    let ValueKind::List(items) = items.kind() else {
        panic!("the pair's first item should be a list");
    };
    assert!(
        items.is_numeric(),
        "the push loop should keep the numeric list unboxed"
    );
    assert_eq!(items.len(), 250, "the push loop built the wrong length");
    assert_eq!(
        number_bits(items.value_at(0).expect("first item")),
        0.0f64.to_bits()
    );
    assert_eq!(
        number_bits(items.value_at(249).expect("last item")),
        249.0f64.to_bits()
    );
    assert_eq!(
        pair.value_at(1).expect("the sum"),
        Value::Number((0..250).sum::<u32>() as f64),
        "for-each summed the numeric list incorrectly"
    );
}

#[test]
fn edge_numeric_list_exact_numeric_bits_for_nan_zero_and_overflow() {
    let originals = vec![
        Value::Number(f64::NAN),
        Value::Number(f64::INFINITY),
        Value::Number(f64::NEG_INFINITY),
        Value::Number(-0.0),
        Value::Number(0.0),
        Value::Number(1.5),
        Value::Number(-2.25),
        // Exact i64 bounds and values past the exact i64 range.
        Value::Number(-9_223_372_036_854_775_808.0),
        Value::Number(9_223_372_036_854_775_808.0),
        Value::Number(9_223_372_036_854_774_784.0),
        Value::Number(f64::MAX),
    ];
    let value = Value::list(originals.clone());
    let ValueKind::List(items) = value.kind() else {
        panic!("Value::list should produce a list");
    };
    assert!(
        items.is_numeric(),
        "the mixed-boundary numeric list should use unboxed storage"
    );
    assert_eq!(items.len(), originals.len());
    for (index, original) in originals.iter().enumerate() {
        assert_eq!(
            number_bits(items.value_at(index).expect("value_at item")),
            number_bits(original.clone()),
            "value_at changed the bits at index {index}"
        );
        assert_eq!(
            number_bits(items.as_slice()[index].clone()),
            number_bits(original.clone()),
            "materialised slice changed the bits at index {index}"
        );
    }

    // Appending through the numeric buffer must invalidate the materialised
    // view without losing NaN or negative-zero payloads.
    let mut mutable = value;
    assert!(mutable.append(Value::Number(f64::NAN)));
    assert!(mutable.append(Value::Number(-0.0)));
    let ValueKind::List(items) = mutable.kind() else {
        unreachable!("append kept the value a list");
    };
    assert_eq!(items.len(), originals.len() + 2);
    assert!(
        items
            .value_at(originals.len())
            .is_some_and(|v| f64::from_bits(number_bits(v)).is_nan()),
        "appended NaN was not preserved"
    );
    assert_eq!(
        number_bits(items.value_at(originals.len() + 1).expect("appended -0.0")),
        (-0.0f64).to_bits(),
        "appended negative zero lost its sign"
    );
    assert_eq!(
        items.as_slice().len(),
        originals.len() + 2,
        "materialising after appends returned a stale cache"
    );
}

#[test]
fn edge_numeric_list_cow_aliasing_and_mixed_fallback_on_both_engines() {
    let source = "set items to [1, 2, 3]\n\
                  set alias to items\n\
                  set items to push(items, 4)\n\
                  append(\"alias\", 5)\n\
                  set mixed to push(items, \"tail\")\n\
                  [items, alias, mixed, length(items), mixed[4]]\n";
    assert_eq!(
        both(source),
        Value::list(vec![
            Value::list(vec![
                Value::Number(1.0),
                Value::Number(2.0),
                Value::Number(3.0),
                Value::Number(4.0),
            ]),
            Value::list(vec![
                Value::Number(1.0),
                Value::Number(2.0),
                Value::Number(3.0),
                Value::Number(5.0),
            ]),
            Value::list(vec![
                Value::Number(1.0),
                Value::Number(2.0),
                Value::Number(3.0),
                Value::Number(4.0),
                Value::Text("tail".to_string()),
            ]),
            Value::Number(4.0),
            Value::Text("tail".to_string()),
        ]),
        "numeric list copy-on-write or mixed fallback aliased unexpectedly"
    );
}

#[test]
fn edge_numeric_list_builtins_and_indexing_on_both_engines() {
    let source = "set xs to push(push(push(push([], 1), 2), 3), 4)\n\
                  [length(xs), xs[0], xs[3], reverse(xs), take(xs, 2), skip(xs, 2), xs]\n";
    assert_eq!(
        both(source),
        Value::list(vec![
            Value::Number(4.0),
            Value::Number(1.0),
            Value::Number(4.0),
            Value::list(vec![
                Value::Number(4.0),
                Value::Number(3.0),
                Value::Number(2.0),
                Value::Number(1.0),
            ]),
            Value::list(vec![Value::Number(1.0), Value::Number(2.0)]),
            Value::list(vec![Value::Number(3.0), Value::Number(4.0)]),
            Value::list(vec![
                Value::Number(1.0),
                Value::Number(2.0),
                Value::Number(3.0),
                Value::Number(4.0),
            ]),
        ]),
        "numeric list builtins or index reads changed the value"
    );
}

#[test]
fn edge_numeric_list_out_of_bounds_and_bad_push_are_errors() {
    for source in [
        "set xs to [1, 2, 3]\nxs[3]\n",
        "set xs to [1, 2, 3]\nxs[999]\n",
        "set xs to [1, 2, 3]\npush(5, 1)\n",
    ] {
        let message = both_refuse(source);
        assert!(
            !message.is_empty(),
            "refusing `{source}` produced an empty message"
        );
    }

    // A constant cannot be rebound through the in-place push shape either.
    let constant = both_refuse("constant xs to [1, 2, 3]\nset xs to push(xs, 4)\n");
    assert!(
        constant.contains("constant"),
        "constant rebind refusal lost its explanation: {constant}"
    );
}

#[test]
fn edge_numeric_list_clone_and_cache_invalidation_do_not_leak_values() {
    let source = "set xs to []\n\
                  set i to 0\n\
                  while i < 20\n\
                      set xs to push(xs, i)\n\
                      set i to i + 1\n\
                  end\n\
                  set ys to xs\n\
                  set xs to push(xs, 20)\n\
                  [length(xs), length(ys), xs[20], ys[19]]\n";
    assert_eq!(
        both(source),
        Value::list(vec![
            Value::Number(21.0),
            Value::Number(20.0),
            Value::Number(20.0),
            Value::Number(19.0),
        ]),
        "cloning a numeric list shared a mutable buffer"
    );
}

#[test]
fn edge_empty_and_singleton_numeric_lists_keep_values_and_lengths() {
    let empty = both("set xs to []\n[length(xs), xs]\n");
    assert_eq!(
        empty,
        Value::list(vec![Value::Number(0.0), Value::list(vec![])]),
        "an empty list must have length zero and stay empty"
    );

    let single = both("set xs to []\nset xs to push(xs, -7)\n[length(xs), xs[0], xs]\n");
    assert_eq!(
        single,
        Value::list(vec![
            Value::Number(1.0),
            Value::Number(-7.0),
            Value::list(vec![Value::Number(-7.0)]),
        ]),
        "a one-element negative numeric list lost its value or length"
    );

    let literal = both("set xs to [4]\nxs[0]\n");
    assert_eq!(
        literal,
        Value::Number(4.0),
        "indexing a single-literal numeric list lost its value"
    );
}

#[test]
fn edge_numeric_list_fractional_promotion_preserves_prior_integers_and_signs() {
    let originals = vec![
        Value::Number(1.0),
        Value::Number(-42.0),
        Value::Number(0.5),
        Value::Number(-2.25),
        Value::Number(-0.0),
    ];
    let value = Value::list(originals.clone());
    let ValueKind::List(items) = value.kind() else {
        panic!("Value::list should produce a list");
    };
    assert!(
        items.is_numeric(),
        "a list promoted from ints to floats should remain an unboxed numeric list"
    );
    for (index, original) in originals.iter().enumerate() {
        assert_eq!(
            number_bits(items.value_at(index).expect("promoted item")),
            number_bits(original.clone()),
            "promoting to f64 changed the bits at index {index}"
        );
    }

    let result = both(
        "set xs to []\n\
         set xs to push(xs, 0)\n\
         set xs to push(xs, 1)\n\
         set xs to push(xs, 0.5)\n\
         set xs to push(xs, 0 - 2.25)\n\
         [length(xs), xs[0], xs[1], xs[2], xs[3]]\n",
    );
    assert_eq!(
        result,
        Value::list(vec![
            Value::Number(4.0),
            Value::Number(0.0),
            Value::Number(1.0),
            Value::Number(0.5),
            Value::Number(-2.25),
        ]),
        "the engines disagreed after a push promoted an integer list to floats"
    );
}

#[test]
fn edge_numeric_list_out_of_bounds_and_non_list_push_are_runtime_errors() {
    let out_of_bounds = tree_walk("set xs to [1, 2, 3]\nxs[3]\n");
    let error = out_of_bounds.expect_err("an out-of-bounds index must be refused");
    assert!(
        matches!(error, Error::Runtime(_, _)),
        "an out-of-bounds numeric list index must be a runtime error, got {error:?}"
    );

    let compiled = bytecode("set xs to [1, 2, 3]\nxs[3]\n");
    assert!(
        compiled.is_err(),
        "the bytecode VM accepted an out-of-bounds numeric list index"
    );

    let bad_push = tree_walk("set xs to [1, 2, 3]\npush(5, 1)\n");
    assert!(
        bad_push.is_err(),
        "push accepted a non-list target in the tree-walker"
    );

    let bad_push_compiled = bytecode("set xs to [1, 2, 3]\npush(5, 1)\n");
    assert!(
        bad_push_compiled.is_err(),
        "push accepted a non-list target in the bytecode VM"
    );
}
