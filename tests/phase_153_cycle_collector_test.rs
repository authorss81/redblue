//! Phase 153 — structural cycle-break collection for reference-counted records.
//!
//! A record can reach itself through a field that holds a function value whose
//! captured scope holds the record again. Value semantics copies on read, so a
//! graph with a cycle is built deliberately; the collector must reclaim it
//! without a tracing GC and without recursing down a deep chain.
//!
//! Everything is observed through `Weak<Fields>`, so a test can tell that the
//! storage was actually freed instead of merely becoming unreachable. No test
//! reads a wall clock, the network or the filesystem.

use std::sync::{Arc, Weak};

use redblue::parser::Stmt;
use redblue::{collect_cycles, Fields, FunctionBody, FunctionValue, Value, ValueKind};

/// The fields storage behind a record value.
fn fields_of(value: &Value) -> &Arc<Fields> {
    match value.kind() {
        ValueKind::Record(fields) => fields,
        other => panic!("expected a record, got {other:?}"),
    }
}

/// A function value that closes over one scope.
fn closure_capturing(name: &str, captured: Fields) -> Value {
    let body = Arc::new(Vec::<Stmt>::new());
    let scopes = Arc::new(vec![captured]);
    Value::Function(Box::new(FunctionValue::new(
        name.to_string(),
        Vec::new(),
        FunctionBody::Statements(body),
        scopes,
    )))
}

/// Build `record.self` back to `record` through a captured closure and return
/// the weak handle that observes whether the record's fields were freed.
///
/// The edge goes through [`force_insert`] rather than [`Value::set_field`]:
/// capturing `record` makes the node shared, so `set_field` would copy the
/// field map and leave the closure pointing at the pre-copy node instead of at
/// the record that holds it. Inserting through the node's owned map closes the
/// cycle on the same node the closure captured.
fn self_cycle() -> (Value, Weak<Fields>) {
    let record = Value::record(Fields::new());
    let watch = Arc::downgrade(fields_of(&record));

    let mut captured = Fields::new();
    captured.insert("record".to_string(), record.clone());
    let closure = closure_capturing("self_cycle", captured);
    force_insert(&record, "self", closure);

    (record, watch)
}

/// Adds a `name` field holding a closure that captures `record`, closing a
/// self-cycle through the record's already-owned field map.
fn add_self_capture(record: &mut Value, name: &str) {
    let mut captured = Fields::new();
    captured.insert("record".to_string(), record.clone());
    let closure = closure_capturing(name, captured);
    force_insert(record, name, closure);
}

/// Writes a field through the map a record already owns.
///
/// The language surface deliberately copies before writing, so it cannot build a
/// two-record or self-capturing cycle. A host embedding the runtime, or a future
/// FFI edge, can, so the collector must survive the shape. This is the one place
/// the tests step past copy-on-write: the value may also be held by a clone in
/// a captured scope, but the whole test is single-threaded and no map is
/// borrowed across the call.
fn force_insert(value: &Value, name: &str, item: Value) {
    let fields = Arc::as_ptr(fields_of(value)) as *mut Fields;
    // SAFETY: this test is the only thread touching the record, and the map is
    // not borrowed across the call. Writing through the owned map instead of
    // copying is what lets the inserted edge land on the node a captured clone
    // still points at.
    unsafe {
        (*fields).insert(name.to_string(), item);
    }
}

/// Two records whose field maps point at each other.
fn two_record_cycle() -> (Value, Value, Weak<Fields>, Weak<Fields>) {
    let a = Value::record(Fields::new());
    let b = Value::record(Fields::new());
    let watch_a = Arc::downgrade(fields_of(&a));
    let watch_b = Arc::downgrade(fields_of(&b));

    force_insert(&a, "peer", b.clone());
    force_insert(&b, "peer", a.clone());

    (a, b, watch_a, watch_b)
}

/// Build a chain `root -> child -> ... -> bottom` and close `bottom` back to
/// `root`, giving a genuine cycle the work list has to break.
///
/// `set_field` copies the shared field map, so closing the loop that way would
/// give `bottom` a fresh empty map instead of an edge to `root` and leave the
/// chain acyclic. The closing edge therefore goes through [`force_insert`],
/// which writes the map the bottom record already owns.
fn deep_cycle(depth: usize) -> (Value, Weak<Fields>) {
    let mut root = Value::record(Fields::new());
    let bottom_watch = Arc::downgrade(fields_of(&root));
    let bottom = root.clone();

    for _ in 0..depth {
        let mut parent = Value::record(Fields::new());
        assert!(parent.set_field("next", root));
        root = parent;
    }

    force_insert(&bottom, "next", root.clone());

    (root, bottom_watch)
}

/// Drops a chain iteratively so the test's own cleanup cannot overflow the
/// stack that the collector is being tested not to overflow.
fn dismantle(mut value: Value) {
    loop {
        let next = match value.kind_mut() {
            ValueKind::Record(fields) => {
                Arc::get_mut(fields).and_then(|fields| fields.shift_remove("next"))
            }
            _ => None,
        };
        match next {
            Some(next) => value = next,
            None => break,
        }
    }
}

#[test]
fn edge_self_cycle_is_reclaimed_by_trial_deletion() {
    let (record, watch) = self_cycle();
    drop(record);

    collect_cycles();

    assert!(
        watch.upgrade().is_none(),
        "the self-cycle's field storage must be freed, not left alive by its own reference"
    );
}

#[test]
fn edge_two_record_cycle_is_reclaimed() {
    let (a, b, watch_a, watch_b) = two_record_cycle();
    drop(a);
    drop(b);

    collect_cycles();

    assert!(
        watch_a.upgrade().is_none(),
        "the first record in a two-record cycle must be freed"
    );
    assert!(
        watch_b.upgrade().is_none(),
        "the second record in a two-record cycle must be freed"
    );
}

#[test]
fn edge_deep_cycle_is_reclaimed_without_recursion() {
    let depth = 5_000;
    let (root, watch) = deep_cycle(depth);
    drop(root);
    assert!(
        watch.upgrade().is_some(),
        "the closing edge must make the chain a real cycle, not a freeable chain"
    );

    collect_cycles();

    assert!(
        watch.upgrade().is_none(),
        "a {depth}-deep cyclic chain must be reclaimed by the work list, not by recursing"
    );
}

#[test]
fn integration_tree_walk_run_reclaims_a_dropped_cycle() {
    use std::collections::HashMap;

    use redblue::Vm;

    let (record, watch) = self_cycle();
    let mut globals = HashMap::new();
    globals.insert("leaked".to_string(), record);

    let mut vm = Vm::new();
    vm.observe_bindings(&[], &globals);
    // The VM keeps its own copy; this one is the last handle outside it.
    drop(globals);

    let tokens = redblue::lexer::Lexer::tokenize("set leaked to nothing\n").expect("source lexes");
    let program = redblue::parser::parse(tokens).expect("source parses");
    vm.run(&program).expect("the program should run");

    assert!(
        watch.upgrade().is_none(),
        "the interpreter's end-of-run collection must free a cycle whose only binding was reassigned"
    );
}

#[test]
fn edge_deeply_nested_acyclic_chain_is_walked_without_recursion() {
    let depth = 20_000;
    let mut root = Value::record(Fields::new());
    let watch = Arc::downgrade(fields_of(&root));
    for _ in 0..depth {
        let mut parent = Value::record(Fields::new());
        assert!(parent.set_field("next", root));
        root = parent;
    }

    collect_cycles();

    assert!(
        watch.upgrade().is_some(),
        "a chain reachable from a live binding must survive collection"
    );

    dismantle(root);
    collect_cycles();
    assert!(
        watch.upgrade().is_none(),
        "the dismantled chain's storage must be released"
    );
}

#[test]
fn a_live_outside_reference_keeps_a_cycle_alive_until_it_is_dropped() {
    let (record, watch) = self_cycle();
    let mut holder = Value::record(Fields::new());
    assert!(holder.set_field("kept", record.clone()));
    // The only strong handle to the cycle is now the live holder.
    drop(record);

    collect_cycles();
    assert!(
        watch.upgrade().is_some(),
        "a cycle reachable from a live record must not be collected"
    );

    drop(holder);
    collect_cycles();
    assert!(
        watch.upgrade().is_none(),
        "once the outside reference is gone the cycle is garbage and must be freed"
    );
}

#[test]
fn shared_field_map_is_counted_once_and_keeps_a_held_cycle() {
    let (cycle, cycle_watch) = self_cycle();

    let mut shared = Arc::new(Fields::new());
    Arc::get_mut(&mut shared)
        .expect("the shared field map is unique before the records are built")
        .insert("cycle".to_string(), cycle.clone());
    let shared_watch = Arc::downgrade(&shared);

    // Two distinct record nodes over one field map, exactly the duplicate the
    // collector must count only once.
    let first = Value::Record(shared.clone());
    let second = Value::Record(shared.clone());
    drop(shared);

    // Keep both records alive only through a garbage cycle. They stay in the
    // snapshot (so their shared map is seen twice) with no outside reference of
    // their own, while the cycle they point at is still held from outside.
    let mut holder = Value::record(Fields::new());
    assert!(holder.set_field("first", first.clone()));
    assert!(holder.set_field("second", second.clone()));
    add_self_capture(&mut holder, "holder");

    drop(first);
    drop(second);
    drop(holder);

    let kept = cycle.clone();
    drop(cycle);

    collect_cycles();

    assert!(
        cycle_watch.upgrade().is_some(),
        "an externally held cycle must survive collection even when two garbage \
         records share the field map that points at it"
    );
    assert!(
        fields_of(&kept).contains_key("self"),
        "the shared field map must be counted once; over-counting would \
         misclassify the held cycle as garbage and clear its fields"
    );
    assert!(
        shared_watch.upgrade().is_none(),
        "the shared field map was garbage and its storage must be freed"
    );

    drop(kept);
    collect_cycles();

    assert!(
        cycle_watch.upgrade().is_none(),
        "once the outside handle drops, the cycle must be collected exactly once"
    );
}

#[test]
fn shared_heap_list_is_counted_once_and_keeps_a_held_cycle() {
    let (cycle, cycle_watch) = self_cycle();

    let items = Arc::new(vec![cycle.clone(), Value::Number(1.0), Value::Number(2.0)]);
    let list_watch = Arc::downgrade(&items);

    let first = Value::List(items.clone());
    let second = Value::List(items.clone());
    for value in [&first, &second] {
        match value.kind() {
            ValueKind::List(items) => assert!(
                !items.is_inline(),
                "the shared list must stay heap-backed so both handles share one Vec"
            ),
            other => panic!("expected a list, got {other:?}"),
        }
    }

    // As with the shared field map, both list nodes are kept alive only by a
    // garbage cycle so the duplicate storage is counted while they are still
    // in the snapshot.
    let mut holder = Value::record(Fields::new());
    assert!(holder.set_field("first", first.clone()));
    assert!(holder.set_field("second", second.clone()));
    add_self_capture(&mut holder, "holder");

    drop(first);
    drop(second);
    drop(items);
    drop(holder);

    let kept = cycle.clone();
    drop(cycle);

    collect_cycles();

    assert!(
        cycle_watch.upgrade().is_some(),
        "an externally held cycle must survive collection even when two garbage \
         lists share the heap Vec that points at it"
    );
    assert!(
        fields_of(&kept).contains_key("self"),
        "the shared heap list must be counted once; over-counting would \
         misclassify the held cycle as garbage and clear its fields"
    );
    assert!(
        list_watch.upgrade().is_none(),
        "the shared heap Vec was garbage and its storage must be freed"
    );

    drop(kept);
    collect_cycles();

    assert!(
        cycle_watch.upgrade().is_none(),
        "once the outside handle drops, the cycle must be collected exactly once"
    );
}

#[test]
fn edge_empty_graph_collection_is_a_noop() {
    let value = Value::record(Fields::new());
    let watch = Arc::downgrade(fields_of(&value));
    drop(value);

    collect_cycles();

    assert!(
        watch.upgrade().is_none(),
        "a record with no edges is freed by reference counting; collection must not revive it"
    );
}

#[test]
#[should_panic(expected = "cycle storage is gone")]
fn edge_collected_cycle_cannot_be_upgraded() {
    let (record, watch) = self_cycle();
    drop(record);
    collect_cycles();

    // Failure assertion: a collected cycle has no storage left to upgrade to.
    let _revived = watch.upgrade().expect("cycle storage is gone");
}

#[test]
fn edge_direct_self_field_cycle_is_reclaimed() {
    let record = Value::record(Fields::new());
    let watch = Arc::downgrade(fields_of(&record));
    force_insert(&record, "self", record.clone());

    drop(record);
    collect_cycles();

    assert!(
        watch.upgrade().is_none(),
        "a record whose field directly holds itself must be reclaimed, not leaked"
    );
}

#[test]
fn edge_two_independent_cycles_are_both_reclaimed() {
    let (first, first_watch) = self_cycle();
    let (second, second_watch) = self_cycle();
    drop(first);
    drop(second);

    collect_cycles();

    assert!(
        first_watch.upgrade().is_none(),
        "the first independent self-cycle must be freed"
    );
    assert!(
        second_watch.upgrade().is_none(),
        "the second independent self-cycle must be freed in the same deterministic pass"
    );
}

#[test]
fn edge_cycle_held_by_live_list_survives_until_the_list_is_dropped() {
    let (record, watch) = self_cycle();
    let list = Value::list(vec![record.clone()]);
    drop(record);

    collect_cycles();
    assert!(
        watch.upgrade().is_some(),
        "a cycle reachable from a live list must not be collected"
    );

    drop(list);
    collect_cycles();
    assert!(
        watch.upgrade().is_none(),
        "once the live list is dropped the cycle must be reclaimed"
    );
}

#[test]
#[should_panic(expected = "cycle storage is gone")]
fn edge_repeated_collection_leaves_no_upgradable_cycle() {
    let (record, watch) = self_cycle();
    drop(record);
    collect_cycles();
    // Collection must be idempotent: a second pass may not revive the cycle.
    collect_cycles();

    let _revived = watch.upgrade().expect("cycle storage is gone");
}
