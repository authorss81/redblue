//! Phase 157 — Perceus in-place value reuse (FBIP).
//!
//! A list or record transformation used to build a fresh heap buffer on every
//! call, even when the handle it was given was the only owner of the storage.
//! These tests pin the uniqueness rule the VM now follows: a transformation
//! that owns the only handle rewrites the buffer in place, a handle that is
//! shared still copies, and a shared alias never observes a write.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use redblue::bytecode::vm::BytecodeVm;
use redblue::bytecode::{compile_source, Chunk};
use redblue::intrusive::{Shared, TYPE_RECORD};
use redblue::stdlib::{builtin_for_owned, StdlibProfile};
use redblue::{Fields, Span, Value, ValueKind};

/// An allocator that counts this thread's allocations, so a transformation
/// that reuses a buffer can be shown to allocate nothing at all.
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

/// The address of a value's list storage, for comparing allocations.
fn list_identity(value: &Value) -> usize {
    let kind = value.kind();
    let ValueKind::List(items) = &kind else {
        panic!("the value is expected to be a list");
    };
    if items.is_inline() {
        value
            .heap_identity()
            .expect("a list value owns a heap node")
    } else {
        items.identity(&kind)
    }
}

/// The address of a record's field storage, for comparing allocations.
fn record_identity(value: &Value) -> usize {
    match value.kind() {
        ValueKind::Record(fields) => Shared::as_ptr(&fields) as *const () as usize,
        _ => panic!("the value is expected to be a record"),
    }
}

/// The items of a list value, as numbers, in order.
fn numbers(value: &Value) -> Vec<i64> {
    let ValueKind::List(items) = value.kind() else {
        panic!("the value is expected to be a list");
    };
    items
        .iter()
        .map(|item| match item.kind() {
            ValueKind::Number(number) => number as i64,
            _ => panic!("the item is expected to be a number"),
        })
        .collect()
}

/// A heap-backed list of three numbers: more than
/// [`redblue::SMALL_LIST_CAPACITY`], so it has a buffer to reuse.
fn heap_list() -> Value {
    Value::list(vec![
        Value::Number(1.0),
        Value::Number(2.0),
        Value::Number(3.0),
    ])
}

/// Runs a source program on the bytecode VM and answers what it printed.
fn run_bytecode(source: &str) -> (Vec<String>, Result<(), String>) {
    let chunk: Chunk = compile_source(source).expect("the program should compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    let result = vm
        .run(&chunk)
        .map(|_| ())
        .map_err(|error| error.to_string());
    (vm.take_output(), result)
}

/// Runs a source program on the tree-walking VM and answers what it printed.
fn run_tree(source: &str) -> (Vec<String>, Result<(), String>) {
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let program = redblue::parser::parse(tokens).expect("source should parse");
    redblue::analyzer::analyze(&program).expect("source should analyze");
    let (mut vm, result) = redblue::run_isolated(&program);
    (
        vm.take_output(),
        result.map(|_| ()).map_err(|error| error.to_string()),
    )
}

/// Calls the owned builtin path the bytecode VM answers a transformation
/// from, with arguments the caller owns.
fn owned(name: &str, mut args: Vec<Value>) -> Result<Option<Value>, redblue::Error> {
    builtin_for_owned(StdlibProfile::Full, Span::unknown(), name, &mut args, false)
}

/// A heap-backed list of four numbers, so every transformation below keeps a
/// result longer than [`redblue::SMALL_LIST_CAPACITY`] and stays heap-backed.
fn heap_list_of_four() -> Value {
    Value::list(vec![
        Value::Number(1.0),
        Value::Number(2.0),
        Value::Number(3.0),
        Value::Number(4.0),
    ])
}

/// Runs one transformation on a list through the owned builtin path and
/// counts this thread's allocations.
fn allocations_of(name: &str, list: Value) -> (Value, usize) {
    let mut args = match name {
        "push" => vec![list, Value::Number(9.0)],
        "reverse" => vec![list],
        "take" => vec![list, Value::Number(3.0)],
        _ => vec![list, Value::Number(1.0)],
    };
    let (answer, allocations) = count_allocations(|| {
        builtin_for_owned(StdlibProfile::Full, Span::unknown(), name, &mut args, false)
            .expect("the transformation should answer")
            .expect("the name is a builtin")
    });
    (answer, allocations)
}

/// The four transformations run on an inline temporary allocate less than the
/// same transformations on a list another binding still holds. This is the
/// claim at the level a program sees: the bytecode VM owns the literal it
/// popped off its stack, so `reverse([1, 2, 3, 4])` rewrites the buffer in
/// place, while the bound spelling has a second handle and copies it.
#[test]
fn edge_a_program_that_transforms_a_fresh_list_allocates_less_than_a_shared_one() {
    let cases = [
        (
            "say reverse([1, 2, 3, 4])\n",
            "set xs to [1, 2, 3, 4]\nsay reverse(xs)\n",
            vec!["[4, 3, 2, 1]"],
        ),
        (
            "say push([1, 2, 3, 4], 9)\n",
            "set xs to [1, 2, 3, 4]\nsay push(xs, 9)\n",
            vec!["[1, 2, 3, 4, 9]"],
        ),
        (
            "say take([1, 2, 3, 4], 3)\n",
            "set xs to [1, 2, 3, 4]\nsay take(xs, 3)\n",
            vec!["[1, 2, 3]"],
        ),
        (
            "say skip([1, 2, 3, 4], 1)\n",
            "set xs to [1, 2, 3, 4]\nsay skip(xs, 1)\n",
            vec!["[2, 3, 4]"],
        ),
    ];
    // Warm up once-in-process lazy tables before measuring so neither arm pays
    // a first-run initialisation cost the other arm does not.
    let _ = run_bytecode_allocations("say 0\n");
    // A collection pass triggered inside a measured run allocates its snapshot
    // and is counted. The candidate mark it reads (`CYCLE_CANDIDATES`) is
    // process-wide, so a test running on a parallel thread arming it mid-run
    // adds that snapshot to whichever arm is being counted at that instant.
    // The noise is additive and rare, so each arm is measured `MEASUREMENTS`
    // times and the cheapest run is its steady-state count: a program cannot
    // allocate fewer than its own allocations.
    const MEASUREMENTS: usize = 5;
    for (fresh_source, bound_source, expected) in cases {
        let mut fresh = (Vec::new(), usize::MAX);
        let mut bound = (Vec::new(), usize::MAX);
        for _ in 0..MEASUREMENTS {
            let measured = run_bytecode_allocations(fresh_source);
            if measured.1 < fresh.1 {
                fresh = measured;
            }
            let measured = run_bytecode_allocations(bound_source);
            if measured.1 < bound.1 {
                bound = measured;
            }
        }
        let (fresh_output, fresh_allocations) = fresh;
        let (bound_output, bound_allocations) = bound;
        assert_eq!(
            fresh_output,
            expected
                .iter()
                .map(|line| line.to_string())
                .collect::<Vec<_>>(),
            "the fresh-list program prints its transformed list"
        );
        assert_eq!(
            bound_output, fresh_output,
            "the bound program prints the same answer"
        );
        assert!(
            fresh_allocations + 2 <= bound_allocations,
            "a program transforming a fresh list should save the replacement buffer and header \
             over a bound list: fresh {fresh_allocations}, bound {bound_allocations} for \
             `{fresh_source}`"
        );
    }
}

/// Runs `source` on the bytecode VM and counts this thread's allocations while
/// the program executes. Compilation happens before counting starts, so the
/// count covers the run rather than the compiler's bookkeeping.
fn run_bytecode_allocations(source: &str) -> (Vec<String>, usize) {
    let chunk: Chunk = compile_source(source).expect("the program should compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    // The cycle candidate mark is process-wide: another test releasing a
    // shared value on its own thread arms it, and this thread's end-of-run
    // collection pass then runs inside `count_allocations` and pays for its
    // snapshot. An uncounted pass here consumes any pending mark first, so a
    // measured run counts the program and not another test's collector.
    redblue::collect_cycles();
    let (result, allocations) = count_allocations(|| {
        vm.run(&chunk)
            .map(|_| ())
            .map_err(|error| error.to_string())
    });
    result.expect("the program should run");
    (vm.take_output(), allocations)
}

#[test]
fn edge_every_transformation_saves_the_replacement_buffer_allocation() {
    // A shared list must allocate the buffer it copies into and the header that
    // owns it. A unique list allocates neither, so the difference between the
    // two measurements is exactly those two allocations for every
    // transformation — the reuse this phase exists to get.
    for name in ["push", "reverse", "take", "skip"] {
        let (_, unique) = allocations_of(name, heap_list_of_four());
        let (_, shared) = {
            let list = heap_list_of_four();
            let keep_alive = list.clone();
            let measured = allocations_of(name, list);
            drop(keep_alive);
            measured
        };
        assert_eq!(
            unique + 2,
            shared,
            "{name} on a unique list should allocate its replacement buffer and \
             its header only when the list is shared: unique {unique}, shared {shared}"
        );
    }
}

#[test]
fn edge_a_shared_list_still_answers_the_same_items() {
    for name in ["push", "reverse", "take", "skip"] {
        let list = heap_list_of_four();
        let keep_alive = list.clone();
        let (answer, _) = allocations_of(name, list);
        let expected = match name {
            "push" => vec![1, 2, 3, 4, 9],
            "reverse" => vec![4, 3, 2, 1],
            "take" => vec![1, 2, 3],
            _ => vec![2, 3, 4],
        };
        assert_eq!(numbers(&answer), expected, "{name} answers its transform");
        assert_eq!(
            numbers(&keep_alive),
            vec![1, 2, 3, 4],
            "{name} does not write through a shared handle"
        );
    }
}

#[test]
fn edge_a_uniquely_owned_list_grows_in_place() {
    let list = heap_list();
    let before = list_identity(&list);
    let asked = owned("push", vec![list, Value::Number(4.0)])
        .expect("push should answer")
        .expect("push is a builtin");
    assert_eq!(
        list_identity(&asked),
        before,
        "a list that is the only owner of its buffer grows in it rather than copying"
    );
    assert_eq!(numbers(&asked), vec![1, 2, 3, 4], "the item was appended");
}

#[test]
fn edge_a_shared_list_copies_before_it_grows() {
    let list = heap_list();
    let alias = list.clone();
    let before = list_identity(&list);
    let asked = owned("push", vec![list, Value::Number(4.0)])
        .expect("push should answer")
        .expect("push is a builtin");
    assert_ne!(
        list_identity(&asked),
        before,
        "a shared list copies before it grows"
    );
    assert_eq!(
        numbers(&alias),
        vec![1, 2, 3],
        "the shared alias does not observe the append"
    );
    assert_eq!(
        numbers(&asked),
        vec![1, 2, 3, 4],
        "the new list has the item"
    );
}

#[test]
fn edge_a_uniquely_owned_list_reverses_in_place() {
    let list = heap_list();
    let before = list_identity(&list);
    let asked = owned("reverse", vec![list])
        .expect("reverse should answer")
        .expect("reverse is a builtin");
    assert_eq!(
        list_identity(&asked),
        before,
        "a unique list reverses its own buffer"
    );
    assert_eq!(numbers(&asked), vec![3, 2, 1], "the order is reversed");
}

#[test]
fn edge_a_shared_alias_is_untouched_by_a_reversal() {
    let list = heap_list();
    let alias = list.clone();
    let before = list_identity(&list);
    let asked = owned("reverse", vec![list])
        .expect("reverse should answer")
        .expect("reverse is a builtin");
    assert_ne!(list_identity(&asked), before, "a shared list copies");
    assert_eq!(numbers(&alias), vec![1, 2, 3], "the alias keeps its order");
    assert_eq!(numbers(&asked), vec![3, 2, 1], "the answer is reversed");
}

#[test]
fn edge_take_and_skip_reuse_a_unique_buffer() {
    let list = heap_list();
    let before = list_identity(&list);
    let taken = owned("take", vec![list, Value::Number(2.0)])
        .expect("take should answer")
        .expect("take is a builtin");
    assert_eq!(
        list_identity(&taken),
        before,
        "take keeps the buffer it was handed"
    );
    assert_eq!(numbers(&taken), vec![1, 2], "take keeps the first items");

    let list = heap_list();
    let before = list_identity(&list);
    let skipped = owned("skip", vec![list, Value::Number(1.0)])
        .expect("skip should answer")
        .expect("skip is a builtin");
    assert_eq!(
        list_identity(&skipped),
        before,
        "skip keeps the buffer it was handed"
    );
    assert_eq!(numbers(&skipped), vec![2, 3], "skip drops the first items");
}

#[test]
fn edge_unicode_items_survive_an_in_place_transformation() {
    let list = Value::list(vec![
        Value::Text("héllo"),
        Value::Text("日本語"),
        Value::Text("🎉"),
    ]);
    let before = list_identity(&list);
    let reversed = owned("reverse", vec![list])
        .expect("reverse should answer")
        .expect("reverse is a builtin");
    assert_eq!(
        list_identity(&reversed),
        before,
        "the buffer is reused for text items as well as numbers"
    );
    let ValueKind::List(items) = reversed.kind() else {
        panic!("the answer is a list");
    };
    let texts: Vec<String> = items.iter().map(|item| item.to_string()).collect();
    assert_eq!(
        texts,
        vec!["🎉".to_string(), "日本語".to_string(), "héllo".to_string()],
        "the multi-byte items are moved without corruption"
    );
}

#[test]
fn edge_nested_lists_keep_their_inner_items_when_reversed_in_place() {
    let inner = Value::list(vec![Value::Number(1.0), Value::Number(2.0)]);
    let inner_before = list_identity(&inner);
    let outer = Value::list(vec![inner.clone(), Value::Number(3.0), Value::Number(4.0)]);
    let before = list_identity(&outer);
    let reversed = owned("reverse", vec![outer])
        .expect("reverse should answer")
        .expect("reverse is a builtin");
    assert_eq!(
        list_identity(&reversed),
        before,
        "the outer buffer is reused"
    );
    let ValueKind::List(items) = reversed.kind() else {
        panic!("the answer is a list");
    };
    let first = items.iter().next().expect("the list is not empty");
    assert_eq!(*first, Value::Number(4.0), "the tail item is now first");
    let nested = items.iter().last().expect("the list is not empty");
    assert_eq!(
        list_identity(nested),
        inner_before,
        "the nested list travels by handle rather than being copied"
    );
    assert_eq!(
        numbers(&inner),
        vec![1, 2],
        "the nested list keeps its items"
    );
}

#[test]
fn edge_overwriting_a_record_field_reuses_its_storage() {
    let mut fields = Fields::new();
    fields.insert("a".to_string(), Value::Number(1.0));
    fields.insert("b".to_string(), Value::Number(2.0));
    let mut record = Value::Record(Shared::new_typed(fields, TYPE_RECORD));
    let before = record_identity(&record);
    assert!(
        record.set_field("a", Value::Number(9.0)),
        "the overwrite lands"
    );
    assert_eq!(
        record_identity(&record),
        before,
        "a repeated key is overwritten in the same field map"
    );
    let ValueKind::Record(fields) = record.kind() else {
        panic!("the value is a record");
    };
    assert_eq!(fields.len(), 2, "the repeated key did not add a field");
    assert_eq!(
        fields.get("a").map(numbers_or_single),
        Some(9.0),
        "the field holds the new number"
    );
}

#[test]
fn edge_take_of_a_whole_list_answers_the_same_buffer() {
    let list = heap_list();
    let before = list_identity(&list);
    let taken = owned("take", vec![list, Value::Number(99.0)])
        .expect("take should answer")
        .expect("take is a builtin");
    assert_eq!(list_identity(&taken), before, "nothing was dropped");
    assert_eq!(numbers(&taken), vec![1, 2, 3], "the whole list is kept");
}

#[test]
fn edge_skip_past_the_end_empties_a_unique_buffer() {
    let list = heap_list();
    let before = list_identity(&list);
    let skipped = owned("skip", vec![list, Value::Number(9.0)])
        .expect("skip should answer")
        .expect("skip is a builtin");
    assert_eq!(
        list_identity(&skipped),
        before,
        "a skip past the end drains the unique buffer it was handed"
    );
    assert!(
        numbers(&skipped).is_empty(),
        "skipping more items than the list holds keeps none"
    );

    let list = heap_list_of_four();
    let before = list_identity(&list);
    let skipped = owned("skip", vec![list, Value::Number(999.0)])
        .expect("skip should answer")
        .expect("skip is a builtin");
    assert_eq!(
        list_identity(&skipped),
        before,
        "a four-item unique buffer is reused when the count is far past its length"
    );
    assert!(
        numbers(&skipped).is_empty(),
        "a count far past the length still keeps nothing"
    );
}

#[test]
fn edge_skip_past_the_end_leaves_a_shared_alias_intact() {
    let list = heap_list();
    let alias = list.clone();
    let before = list_identity(&list);
    let skipped = owned("skip", vec![list, Value::Number(999.0)])
        .expect("skip should answer")
        .expect("skip is a builtin");
    assert_ne!(
        list_identity(&skipped),
        before,
        "a shared list copies its empty answer instead of draining the alias"
    );
    assert!(
        numbers(&skipped).is_empty(),
        "skipping past the end keeps none from a shared list too"
    );
    assert_eq!(
        numbers(&alias),
        vec![1, 2, 3],
        "the shared alias keeps its items"
    );
}

#[test]
fn edge_a_unique_record_field_write_reuses_its_storage() {
    let mut fields = Fields::new();
    fields.insert("a".to_string(), Value::Number(1.0));
    let mut record = Value::Record(Shared::new_typed(fields, TYPE_RECORD));
    let before = record_identity(&record);
    assert!(record.set_field("b", Value::Number(2.0)), "the write lands");
    assert_eq!(
        record_identity(&record),
        before,
        "a unique record writes into its own field map"
    );
    let ValueKind::Record(fields) = record.kind() else {
        panic!("the value is still a record");
    };
    assert_eq!(fields.len(), 2, "the field was added");
}

#[test]
fn edge_a_shared_record_alias_is_untouched_by_a_field_write() {
    let mut fields = Fields::new();
    fields.insert("a".to_string(), Value::Number(1.0));
    let record = Value::Record(Shared::new_typed(fields, TYPE_RECORD));
    let mut writer = record.clone();
    assert!(writer.set_field("a", Value::Number(9.0)), "the write lands");
    let ValueKind::Record(shared_fields) = record.kind() else {
        panic!("the value is a record");
    };
    assert_eq!(
        shared_fields.get("a").map(numbers_or_single),
        Some(1.0),
        "the alias does not observe the write"
    );
}

/// A number, for comparing a record field written as a number.
fn numbers_or_single(value: &Value) -> f64 {
    match value.kind() {
        ValueKind::Number(number) => number,
        _ => panic!("the field is expected to be a number"),
    }
}

#[test]
fn edge_an_empty_list_transforms_without_a_buffer() {
    let reversed = owned("reverse", vec![Value::list(Vec::new())])
        .expect("reverse should answer")
        .expect("reverse is a builtin");
    assert_eq!(numbers(&reversed), Vec::<i64>::new(), "empty stays empty");

    let taken = owned("take", vec![Value::list(Vec::new()), Value::Number(3.0)])
        .expect("take should answer")
        .expect("take is a builtin");
    assert_eq!(
        numbers(&taken),
        Vec::<i64>::new(),
        "an empty list has no item"
    );

    let skipped = owned("skip", vec![Value::list(Vec::new()), Value::Number(3.0)])
        .expect("skip should answer")
        .expect("skip is a builtin");
    assert_eq!(numbers(&skipped), Vec::<i64>::new(), "nothing to drop");
}

#[test]
fn edge_a_singleton_list_reverses_to_the_same_singleton() {
    let list = Value::list(vec![Value::Number(7.0)]);
    let reversed = owned("reverse", vec![list])
        .expect("reverse should answer")
        .expect("reverse is a builtin");
    assert_eq!(numbers(&reversed), vec![7], "one item is its own reverse");
    let kind = reversed.kind();
    assert!(
        matches!(&kind, ValueKind::List(items) if items.is_inline()),
        "the only item stays inline instead of allocating list storage"
    );
}

#[test]
fn edge_push_of_a_non_list_is_refused_by_the_owned_path() {
    let error = owned("push", vec![Value::Text("not a list"), Value::Number(1.0)])
        .expect_err("a text cannot be pushed to");
    assert_eq!(
        error.to_string(),
        "RuntimeError: push requires a list and a value",
        "the refusal names the shape the builtin needs"
    );
}

#[test]
fn edge_push_without_two_arguments_is_refused_by_the_owned_path() {
    let error = owned("push", vec![heap_list()]).expect_err("push needs a value");
    assert_eq!(
        error.to_string(),
        "RuntimeError: push requires a list and a value",
        "the refusal names the shape the builtin needs"
    );
}

#[test]
fn edge_take_of_a_fractional_count_is_refused() {
    let error = owned("take", vec![heap_list(), Value::Number(1.5)])
        .expect_err("a fractional count is not a number of items");
    assert_eq!(
        error.to_string(),
        "RuntimeError: take requires a whole number of items, got 1.5",
        "the refusal keeps the wording the borrowed path uses"
    );
}

#[test]
fn edge_a_program_that_reuses_a_list_keeps_its_alias() {
    let source = "set xs to [1, 2, 3]\n\
                  set ys to xs\n\
                  set xs to push(xs, 4)\n\
                  say ys\n\
                  say xs\n";
    let (output, result) = run_bytecode(source);
    result.expect("the program should run");
    assert_eq!(
        output,
        vec!["[1, 2, 3]".to_string(), "[1, 2, 3, 4]".to_string()],
        "the alias keeps the items it was bound to"
    );
    let (tree_output, tree_result) = run_tree(source);
    tree_result.expect("the tree VM should run the same program");
    assert_eq!(tree_output, output, "the two engines agree");
}

#[test]
fn edge_a_program_that_transforms_a_fresh_list_prints_it() {
    let source = "say push([1, 2, 3], 4)\n\
                  say reverse([1, 2, 3])\n\
                  say take([1, 2, 3], 2)\n\
                  say skip([1, 2, 3], 1)\n";
    let (output, result) = run_bytecode(source);
    result.expect("the program should run");
    assert_eq!(
        output,
        vec![
            "[1, 2, 3, 4]".to_string(),
            "[3, 2, 1]".to_string(),
            "[1, 2]".to_string(),
            "[2, 3]".to_string(),
        ],
        "the owned path answers the transformations its borrowed path does"
    );
    let (tree_output, tree_result) = run_tree(source);
    tree_result.expect("the tree VM should run the same program");
    assert_eq!(tree_output, output, "the two engines agree");
}

#[test]
fn edge_a_declared_push_wins_over_the_reuse_path() {
    let source = "to push(a, b)\n\
                      say \"mine\"\n\
                  end\n\
                  say push([1, 2], 3)\n";
    let (output, result) = run_bytecode(source);
    result.expect("the program should run");
    assert_eq!(
        output,
        vec!["mine".to_string(), "nothing".to_string()],
        "a function the program declared is the meaning of the name"
    );
    let (tree_output, tree_result) = run_tree(source);
    tree_result.expect("the tree VM should run the same program");
    assert_eq!(tree_output, output, "the two engines agree");
}

#[test]
fn edge_a_negative_count_is_treated_as_zero_on_a_unique_buffer() {
    let list = heap_list();
    let before = list_identity(&list);
    let taken = owned("take", vec![list, Value::Number(-1.0)])
        .expect("take should answer")
        .expect("take is a builtin");
    assert_eq!(
        list_identity(&taken),
        before,
        "a negative take keeps the buffer and truncates it in place"
    );
    assert!(
        numbers(&taken).is_empty(),
        "a negative count keeps no items"
    );

    let list = heap_list();
    let before = list_identity(&list);
    let skipped = owned("skip", vec![list, Value::Number(-2.0)])
        .expect("skip should answer")
        .expect("skip is a builtin");
    assert_eq!(
        list_identity(&skipped),
        before,
        "a negative skip leaves the unique buffer untouched"
    );
    assert_eq!(
        numbers(&skipped),
        vec![1, 2, 3],
        "dropping a negative number of items drops nothing"
    );
}

#[test]
fn edge_a_non_finite_count_is_refused_and_keeps_its_arguments() {
    let mut args = vec![heap_list(), Value::Number(f64::NAN)];
    let before = list_identity(&args[0]);
    let error = builtin_for_owned(
        StdlibProfile::Full,
        Span::unknown(),
        "take",
        &mut args,
        false,
    )
    .expect_err("NaN is not a finite count");
    assert!(
        error.to_string().contains("finite number of items"),
        "the refusal explains that the count must be finite: {error}"
    );
    assert_eq!(args.len(), 2, "the refused count leaves both arguments");
    assert_eq!(
        list_identity(&args[0]),
        before,
        "the list handle was not consumed by a refused count"
    );

    let mut args = vec![heap_list(), Value::Number(f64::INFINITY)];
    let error = builtin_for_owned(
        StdlibProfile::Full,
        Span::unknown(),
        "skip",
        &mut args,
        false,
    )
    .expect_err("infinity is not a finite count");
    assert!(
        error.to_string().contains("finite number of items"),
        "the refusal covers infinity as well: {error}"
    );
    assert_eq!(args.len(), 2, "the refused count leaves both arguments");
}

#[test]
fn edge_reverse_with_extra_arguments_is_refused_by_the_owned_path() {
    let error = owned("reverse", vec![heap_list(), Value::Number(1.0)])
        .expect_err("reverse takes exactly one list");
    assert_eq!(
        error.to_string(),
        "RuntimeError: reverse requires one list",
        "the wrong-arity refusal keeps the borrowed path's wording"
    );
}

#[test]
fn edge_skip_of_a_non_list_is_refused_by_the_owned_path() {
    let mut args = vec![Value::Text("not a list"), Value::Number(1.0)];
    let error = builtin_for_owned(
        StdlibProfile::Full,
        Span::unknown(),
        "skip",
        &mut args,
        false,
    )
    .expect_err("a text cannot be skipped");
    assert_eq!(
        error.to_string(),
        "RuntimeError: skip requires a list and a number",
        "the type-mismatch refusal names the shape skip needs"
    );
    assert_eq!(args.len(), 2, "the refusal leaves the arguments intact");
}

#[test]
fn edge_a_list_reached_through_a_record_field_copies_before_it_transforms() {
    let source = "set holder to {items: [1, 2, 3, 4]}\n\
                  say reverse(holder.items)\n\
                  say holder.items\n";
    let (output, result) = run_bytecode(source);
    result.expect("the program should run");
    assert_eq!(
        output,
        vec!["[4, 3, 2, 1]".to_string(), "[1, 2, 3, 4]".to_string()],
        "the uniqueness query answers shared for a field's list, so reverse copies \
         and the record keeps its own order"
    );
    let (tree_output, tree_result) = run_tree(source);
    tree_result.expect("the tree VM should run the same program");
    assert_eq!(tree_output, output, "the two engines agree");
}
