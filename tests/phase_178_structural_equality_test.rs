//! Phase 178 — cycle-safe structural equality.
//!
//! A record can reach itself through a field that holds a function value whose
//! captured scope holds the record again. Value semantics copy on read, so the
//! language cannot build that graph by writing a field, but a host embedding the
//! runtime can (phase 153 already tests the collector against exactly this
//! shape). Equality used to recurse through the cycle until the stack was gone,
//! and a structure nested deeper than the stack did the same.
//!
//! The tests below compare such values directly through [`Value`]'s `PartialEq`
//! and never print one: `Debug` would recurse down the same cycle, so an
//! assertion message names the shape instead of the value.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;

use redblue::bytecode::compile_source;
use redblue::bytecode::vm::BytecodeVm;
use redblue::parser::Stmt;
use redblue::{
    run_source_value, CapturedScope, Fields, FunctionBody, FunctionValue, Shared, Span, Value,
    ValueKind,
};

/// Counts allocations made on the measuring thread while a closure runs.
///
/// Thread-local so the other tests in this binary, which run in parallel, do
/// not pollute a measured window.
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

fn count_allocations<T>(measure: impl FnOnce() -> T) -> (T, usize) {
    COUNT.with(|count| count.set(0));
    COUNTING.with(|counting| counting.set(true));
    let value = measure();
    COUNTING.with(|counting| counting.set(false));
    let count = COUNT.with(|count| count.get());
    (value, count)
}

/// The fields storage behind a record value.
fn fields_of(value: &Value) -> &Shared<Fields> {
    match value.kind() {
        ValueKind::Record(fields) => fields,
        _ => panic!("expected a record"),
    }
}

/// A function value that closes over one scope.
fn closure_capturing(name: &str, captured: CapturedScope) -> Value {
    closure_with_scopes(name, vec![captured])
}

/// A function value closing over the given scopes, in order.
fn closure_with_scopes(name: &str, scopes: Vec<CapturedScope>) -> Value {
    let body = Arc::new(Vec::<Stmt>::new());
    Value::Function(Box::new(FunctionValue::new(
        name.to_string(),
        Vec::new(),
        FunctionBody::Statements(body),
        Arc::new(scopes),
    )))
}

/// Writes a field through the map a record already owns.
///
/// The language surface copies before writing, so it cannot close a cycle; this
/// is the same escape hatch phase 153 uses to build one. The whole test is
/// single-threaded and no map is borrowed across the call.
fn force_insert(value: &Value, name: &str, item: Value) {
    let fields = Shared::as_ptr(fields_of(value)) as *mut Fields;
    // SAFETY: this test is the only thread touching the record and the map is
    // not borrowed across the call.
    unsafe {
        (*fields).insert(name.to_string(), item);
    }
    value.register_cycle_candidate();
}

/// The fields storage behind an object value.
fn object_fields_of(value: &Value) -> &Shared<Fields> {
    match value.kind() {
        ValueKind::Object(object) => &object.fields,
        other => panic!("expected an object, got {other:?}"),
    }
}

/// Writes a field through the map an object already owns, the object
/// counterpart of [`force_insert`].
fn force_insert_object(value: &Value, name: &str, item: Value) {
    let fields = Shared::as_ptr(object_fields_of(value)) as *mut Fields;
    // SAFETY: single-threaded test; the map is not borrowed across the call.
    unsafe {
        (*fields).insert(name.to_string(), item);
    }
    value.register_cycle_candidate();
}

/// A record holding `value` and a `self` field that reaches back to it through
/// a closure's captured scope.
fn self_cycle_holding(value: Value) -> Value {
    let mut record = Value::record(Fields::new());
    assert!(record.set_field("value", value), "the field must be new");

    let mut captured = CapturedScope::new();
    captured.insert("record".to_string(), record.clone());
    force_insert(&record, "self", closure_capturing("self_cycle", captured));

    record
}

/// A record whose own field map holds the record itself: a direct record ->
/// record cycle rather than one routed through a closure.
fn direct_cycle_holding(value: Value) -> Value {
    let mut record = Value::record(Fields::new());
    assert!(record.set_field("value", value), "the field must be new");
    force_insert(&record, "self", record.clone());
    record
}

/// An object whose own field map holds the object itself.
fn cyclic_object_holding(value: Value) -> Value {
    let object = Value::object("Node".to_string(), Fields::new());
    force_insert_object(&object, "self", object.clone());
    force_insert_object(&object, "value", value);
    object
}

/// A heap-backed list whose first item is the list itself and whose second
/// item is `value`.
fn cyclic_list_holding(value: Value) -> Value {
    let items = Shared::new_typed(
        vec![Value::Nothing(), value, Value::Nothing()],
        redblue::intrusive::TYPE_LIST,
    );
    let list = Value::List(items.clone());
    let raw = Shared::as_ptr(&items) as *mut Vec<Value>;
    // SAFETY: single-threaded test; the shared Vec is mutated only here while
    // the list already owns the same allocation.
    unsafe {
        (&mut *raw)[0] = list.clone();
    }
    list.register_cycle_candidate();
    list
}

/// A chain of `depth` one-item lists around `leaf`.
fn nested_lists(depth: usize, leaf: Value) -> Value {
    let mut value = leaf;
    for _ in 0..depth {
        value = Value::list(vec![value]);
    }
    value
}

/// The tree-walking engine's value for `source`.
#[track_caller]
fn tree(source: &str) -> Result<Value, String> {
    run_source_value(source).map_err(|error| error.message().to_string())
}

/// The bytecode engine's value for `source`.
#[track_caller]
fn bytecode(source: &str) -> Result<Value, String> {
    let chunk = match compile_source(source) {
        Ok(chunk) => chunk,
        Err(error) => return Err(error.message().to_string()),
    };
    let mut vm = BytecodeVm::new();
    vm.run(&chunk).map_err(|error| error.message().to_string())
}

/// Runs `source` on both engines and asserts both refuse it with `needle`.
#[track_caller]
fn both_refuse(source: &str, needle: &str) {
    for (engine, result) in [
        ("tree-walker", tree(source)),
        ("bytecode VM", bytecode(source)),
    ] {
        let message = result.expect_err("the program must be refused");
        assert!(
            message.contains(needle),
            "the {engine}'s refusal does not mention '{needle}':\n{source}\n{message}"
        );
    }
}

/// Serialises the tests in this binary.
///
/// The cycle collector is process-global: every collection walks the live
/// registry of every thread. When several tests in this binary hold 20,000-deep
/// value graphs at once, each collection scans all of them and the run becomes
/// quadratic (over eight minutes instead of under two seconds). The lock does
/// not change what any test asserts; it keeps one large graph alive at a time.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[test]
fn edge_identical_self_cycles_compare_equal() {
    let _serial = serial();
    let left = self_cycle_holding(Value::Number(1.0));
    let right = self_cycle_holding(Value::Number(1.0));

    assert!(
        left == left,
        "a cyclic record must be equal to itself without recursing forever"
    );
    assert!(
        left == right,
        "two separately built self-cycles holding the same value are coinductively equal"
    );
}

#[test]
fn edge_differing_cycles_compare_unequal() {
    let _serial = serial();
    let one = self_cycle_holding(Value::Number(1.0));
    let two = self_cycle_holding(Value::Number(2.0));
    assert!(
        !(one == two),
        "two self-cycles that differ in the value they hold must be unequal"
    );

    // A cycle whose leaf is itself a nested structure, differing only inside
    // that structure, must still reach the difference.
    let nested_one = self_cycle_holding(Value::list(vec![Value::Text("a".to_string())]));
    let nested_two = self_cycle_holding(Value::list(vec![Value::Text("b".to_string())]));
    assert!(
        !(nested_one == nested_two),
        "a difference nested below a cycle must still make the cycles unequal"
    );
}

#[test]
fn edge_direct_record_cycle_compares_without_overflow() {
    let _serial = serial();
    let left = direct_cycle_holding(Value::Number(1.0));
    let same = direct_cycle_holding(Value::Number(1.0));
    let different = direct_cycle_holding(Value::Number(2.0));

    assert!(
        left == left,
        "a record that is its own field must compare equal to itself"
    );
    assert!(
        left == same,
        "two separately built direct record cycles with equal fields are equal"
    );
    assert!(
        !(left == different),
        "direct record cycles that differ in another field are unequal"
    );
}

#[test]
fn edge_cyclic_object_and_list_compare_without_overflow() {
    let _serial = serial();
    let object = cyclic_object_holding(Value::Number(1.0));
    let same_object = cyclic_object_holding(Value::Number(1.0));
    let different_object = cyclic_object_holding(Value::Number(2.0));
    assert!(
        object == object,
        "an object that is its own field must compare equal to itself"
    );
    assert!(
        object == same_object,
        "two separately built cyclic objects with equal fields are equal"
    );
    assert!(
        !(object == different_object),
        "cyclic objects that differ in another field are unequal"
    );

    let list = cyclic_list_holding(Value::Number(1.0));
    let same_list = cyclic_list_holding(Value::Number(1.0));
    let different_list = cyclic_list_holding(Value::Number(2.0));
    assert!(
        list == list,
        "a list that holds itself must compare equal to itself"
    );
    assert!(
        list == same_list,
        "two separately built cyclic lists with equal items are equal"
    );
    assert!(
        !(list == different_list),
        "cyclic lists that differ in another item are unequal"
    );
}

#[test]
fn edge_deeply_nested_lists_compare_without_stack_overflow() {
    let _serial = serial();
    let depth = 20_000;
    let left = nested_lists(depth, Value::Number(1.0));
    let right = nested_lists(depth, Value::Number(1.0));
    let different = nested_lists(depth, Value::Number(2.0));

    assert!(
        left == right,
        "a {depth}-deep chain of lists must compare equal to a copy built the same way"
    );
    assert!(
        !(left == different),
        "a difference at the bottom of a {depth}-deep chain must be found"
    );

    // Dropping the chains runs the iterative drop; no dismantling loop is
    // needed.
    drop(left);
    drop(right);
    drop(different);
}

#[test]
fn edge_deep_lists_compare_through_is_and_in_on_both_engines() {
    let _serial = serial();
    let depth = 20_000;
    // The loop builds both chains; `is` and `is in` run while they are live,
    // then reassigning each binding to `nothing` lets the language drop the
    // whole 20,000-deep chain through the iterative `Drop` implementation.
    let source = format!(
        "\
set x to 1
repeat {depth} times
    set x to [x]
end
set y to 1
repeat {depth} times
    set y to [y]
end
set same to x is y
set member to x is in [y]
set absent to x is in [42]
set x to nothing
set y to nothing
[same, member, absent]
"
    );
    let expected = Value::list(vec![
        Value::YesNo(true),
        Value::YesNo(true),
        Value::YesNo(false),
    ]);
    for (engine, result) in [
        ("tree-walker", tree(&source)),
        ("bytecode VM", bytecode(&source)),
    ] {
        let value =
            result.unwrap_or_else(|message| panic!("{engine} refused the deep program: {message}"));
        assert!(
            value == expected,
            "{engine} must answer yes, yes, no for deep `is`/`is in`"
        );
    }
}

#[test]
fn edge_record_field_order_does_not_affect_equality() {
    let _serial = serial();
    let mut first = Value::record(Fields::new());
    assert!(first.set_field("a", Value::Number(1.0)));
    assert!(first.set_field("b", Value::Number(2.0)));

    let mut second = Value::record(Fields::new());
    assert!(second.set_field("b", Value::Number(2.0)));
    assert!(second.set_field("a", Value::Number(1.0)));

    assert!(
        first == second,
        "field order must not decide record equality, matching IndexMap's own rule"
    );
}

#[test]
fn edge_non_finite_numbers_are_refused_on_both_engines() {
    let _serial = serial();
    assert!(
        Value::number(f64::NAN, Span::new(1, 1)).is_err(),
        "a NaN must not be constructible as a value"
    );
    assert!(
        Value::number(f64::INFINITY, Span::new(1, 1)).is_err(),
        "an infinity must not be constructible as a value"
    );
    assert!(
        Value::number(f64::NEG_INFINITY, Span::new(1, 1)).is_err(),
        "a negative infinity must not be constructible as a value"
    );

    // The SPEC rule "a number is always finite" refuses the division that would
    // produce NaN or an infinity, on both engines, with a named error.
    both_refuse("set bad to 0 / 0", "zero");
    both_refuse("set bad to 1 / 0", "zero");
}

#[test]
fn edge_negative_zero_equals_positive_zero() {
    let _serial = serial();
    let negative = Value::number(-0.0, Span::new(1, 1)).expect("-0.0 is finite");
    let positive = Value::number(0.0, Span::new(1, 1)).expect("0.0 is finite");
    assert!(
        negative == positive,
        "-0.0 and 0.0 must compare equal, as `f64` equality does"
    );
    assert!(
        positive == negative,
        "0.0 and -0.0 must compare equal in both directions"
    );
    // Equality is symmetric and reflexive for the same signed zero.
    assert!(negative == negative, "-0.0 must equal itself");
}

/// A captured scope holding fewer bindings than the other is a different
/// scope; comparing only the names the left scope has would call a strict
/// subset equal to its superset.
#[test]
fn edge_function_capture_scope_length_decides_equality() {
    let _serial = serial();
    let mut one = CapturedScope::new();
    one.insert("a".to_string(), Value::Number(1.0));
    let mut two = CapturedScope::new();
    two.insert("a".to_string(), Value::Number(1.0));
    two.insert("b".to_string(), Value::Number(2.0));

    let narrow = closure_with_scopes("inner", vec![one.clone()]);
    let wide = closure_with_scopes("inner", vec![one.clone(), two]);
    let same = closure_with_scopes("inner", vec![one]);

    assert!(
        !(narrow == wide),
        "a captured scope with one binding must not equal one with two"
    );
    assert!(
        !(wide == narrow),
        "the subset check must not depend on argument order"
    );
    assert!(
        narrow == same,
        "closures capturing equal scopes with equal counts must compare equal"
    );
}

/// The same capture-length difference reached through the language: two
/// declarations with the same name and parameters in branches over scopes of
/// different sizes answer `no` to `is` on both engines.
#[test]
fn edge_same_named_closures_over_different_scope_sizes_are_unequal() {
    let _serial = serial();
    let source = "\
to build(flag)
    if flag then
        set a to 1
        to inner()
            give back a
        end
        give back inner
    else
        set a to 1
        set b to 2
        to inner()
            give back a
        end
        give back inner
    end
end
set f to build(yes)
set g to build(no)
f is g
";
    for (engine, result) in [
        ("tree-walker", tree(source)),
        ("bytecode VM", bytecode(source)),
    ] {
        let value = result
            .unwrap_or_else(|message| panic!("{engine} refused the closure comparison: {message}"));
        assert!(
            value == Value::YesNo(false),
            "{engine} must not call closures over scopes of different sizes equal"
        );
    }
}

/// A representationally identical handle (shared storage or matching captured
/// Arc) is equal by pointer identity without walking or allocating, and a
/// scalar comparison allocates no work buffers either.
#[test]
fn edge_identity_comparisons_allocate_no_work_buffers() {
    let _serial = serial();
    let record = Value::record(Fields::new());
    let same_record = record.clone();
    let list = Value::list(vec![Value::Number(1.0), Value::Number(2.0)]);
    let same_list = list.clone();
    let number = Value::Number(1.0);
    let same_number = number.clone();

    let (record_equal, record_allocations) = count_allocations(|| record == same_record);
    assert!(record_equal, "a cloned record must equal its original");
    assert_eq!(
        record_allocations, 0,
        "comparing two handles to the same record must allocate no work buffers"
    );

    let (list_equal, list_allocations) = count_allocations(|| list == same_list);
    assert!(list_equal, "a cloned list must equal its original");
    assert_eq!(
        list_allocations, 0,
        "comparing two handles to the same list must allocate no work buffers"
    );

    let (number_equal, number_allocations) = count_allocations(|| number == same_number);
    assert!(number_equal, "a cloned number must equal its original");
    assert_eq!(
        number_allocations, 0,
        "a scalar comparison must not allocate a visited set or work list"
    );
}

/// A deep value dropped by its last handle must be released iteratively, not
/// through one recursive `Drop` frame per level.
#[test]
fn edge_deep_chains_drop_without_stack_overflow() {
    let _serial = serial();
    drop(nested_lists(50_000, Value::Number(1.0)));

    // Lists longer than the inline capacity route through the heap `Vec`
    // payload take in the iterative drop.
    let mut heap_chain = Value::Number(1.0);
    for _ in 0..20_000 {
        heap_chain = Value::list(vec![
            heap_chain,
            Value::Number(0.0),
            Value::Number(0.0),
            Value::Number(0.0),
        ]);
    }
    drop(heap_chain);

    // Record field maps take the shared `Fields` payload path.
    let mut records = Value::Number(1.0);
    for _ in 0..20_000 {
        let mut record = Value::record(Fields::new());
        assert!(record.set_field("next", records));
        records = record;
    }
    drop(records);
}

/// A language program that builds a deep chain and reassigns the binding lets
/// the drop run rather than dismantling the chain by walking down it.
#[test]
fn edge_language_drops_a_deep_chain_when_the_binding_is_reassigned() {
    let _serial = serial();
    let depth = 20_000;
    let source = format!(
        "\
set x to 1
repeat {depth} times
    set x to [x]
end
set x to nothing
x is nothing
"
    );
    for (engine, result) in [
        ("tree-walker", tree(&source)),
        ("bytecode VM", bytecode(&source)),
    ] {
        let value = result.unwrap_or_else(|message| {
            panic!("{engine} failed while dropping a {depth}-deep chain: {message}")
        });
        assert!(
            value == Value::YesNo(true),
            "{engine} must finish after the binding releases the deep chain"
        );
    }
}

/// A cycle around `nothing` has no scalar leaf to differ on, so its equality is
/// decided by the container structure alone: identical empty cycles compare
/// equal, and an empty cycle is not equal to one holding a value.
#[test]
fn edge_identical_empty_cycles_compare_equal() {
    let _serial = serial();
    let empty_record = direct_cycle_holding(Value::Nothing());
    let record_twin = direct_cycle_holding(Value::Nothing());
    assert!(
        empty_record == empty_record,
        "a record cycle around nothing must equal itself"
    );
    assert!(
        empty_record == record_twin,
        "two separately built record cycles around nothing must be equal"
    );

    let empty_object = cyclic_object_holding(Value::Nothing());
    let object_twin = cyclic_object_holding(Value::Nothing());
    assert!(
        empty_object == empty_object,
        "an object cycle around nothing must equal itself"
    );
    assert!(
        empty_object == object_twin,
        "two separately built object cycles around nothing must be equal"
    );

    let filled = cyclic_object_holding(Value::Number(1.0));
    assert!(
        !(empty_object == filled),
        "a cyclic object holding nothing must differ from one holding a number"
    );
}

/// Cycles are only equal to cycles of the same container kind; a record cycle,
/// an object cycle and a list cycle holding the same scalar are three different
/// values.
#[test]
fn edge_cycles_of_different_kinds_compare_unequal() {
    let _serial = serial();
    let record = direct_cycle_holding(Value::Number(1.0));
    let object = cyclic_object_holding(Value::Number(1.0));
    let list = cyclic_list_holding(Value::Number(1.0));

    assert!(
        !(record == object),
        "a record cycle must not equal an object cycle"
    );
    assert!(
        !(record == list),
        "a record cycle must not equal a list cycle"
    );
    assert!(
        !(object == list),
        "an object cycle must not equal a list cycle"
    );

    let other_record = direct_cycle_holding(Value::Number(2.0));
    assert!(
        !(record == other_record),
        "same-kind cycles that differ at the leaf must be unequal"
    );
}

/// `is` still refuses a mixed date/number pair after the scan has descended a
/// deep chain on both sides; the failure is a clean error, not a stack overflow
/// or a silent `no`.
#[test]
fn edge_deep_mixed_kind_equality_is_refused_on_both_engines() {
    let _serial = serial();
    let source = "\
set left to time.date(2024, 1, 1)
repeat 50 times
    set left to [left]
end
set right to 5
repeat 50 times
    set right to [right]
end
set same to left is right
same
";
    let result = run_source_value(source);
    assert!(
        result.is_err(),
        "the tree-walker must refuse a mixed date/number pair below a deep chain"
    );
    both_refuse(source, "date");
}
