//! Phase 153 — structural cycle-break collection for reference-counted records.
//!
//! A record can reach itself through a field that holds a function value whose
//! captured scope holds the record again. Value semantics copies on read, so a
//! graph with a cycle is built deliberately; the collector must reclaim it
//! without a tracing GC and without recursing down a deep chain.
//!
//! Everything is observed through `SharedWeak<Fields>`, so a test can tell that the
//! storage was actually freed instead of merely becoming unreachable. No test
//! reads a wall clock, the network or the filesystem.

use std::sync::{Arc, Barrier, Mutex, MutexGuard};

use redblue::intrusive::SharedWeak;
use redblue::parser::Stmt;
use redblue::{collect_cycles, Fields, FunctionBody, FunctionValue, Shared, Value, ValueKind};

/// Serialises the tests in this file.
///
/// The cycle registry is process-wide, so a collector run by one test can walk a
/// value another test is still building with the raw-map `force_insert` escape
/// hatch. Running the tests one at a time keeps those writes from racing a
/// reader on another test thread; the production code has no such
/// unsynchronised writer.
static TEST_LOCK: Mutex<()> = Mutex::new(());

fn test_lock() -> MutexGuard<'static, ()> {
    TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The fields storage behind a record value.
fn fields_of(value: &Value) -> Shared<Fields> {
    match value.kind() {
        ValueKind::Record(fields) => fields,
        other => panic!("expected a record, got {other:?}"),
    }
}

/// A function value that closes over one scope.
fn closure_capturing(name: &str, captured: indexmap::IndexMap<String, Value>) -> Value {
    let body = Arc::new(Vec::<Stmt>::new());
    let scopes = Arc::new(vec![captured.into()]);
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
fn self_cycle() -> (Value, SharedWeak<Fields>) {
    let record = Value::record(Fields::new());
    let watch = Shared::downgrade(&fields_of(&record));

    let mut captured = indexmap::IndexMap::new();
    captured.insert("record".to_string(), record.clone());
    let closure = closure_capturing("self_cycle", captured);
    force_insert(&record, "self", closure);

    (record, watch)
}

/// Adds a `name` field holding a closure that captures `record`, closing a
/// self-cycle through the record's already-owned field map.
fn add_self_capture(record: &mut Value, name: &str) {
    let mut captured = indexmap::IndexMap::new();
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
    let fields = Shared::as_ptr(&fields_of(value)) as *mut Fields;
    // SAFETY: this test is the only thread touching the record, and the map is
    // not borrowed across the call. Writing through the owned map instead of
    // copying is what lets the inserted edge land on the node a captured clone
    // still points at.
    unsafe {
        (*fields).insert(name.to_string(), item);
    }
    // The runtime's own writes register through `kind_mut`; this escape hatch
    // steps past the guard to keep the shared node's identity, so it must
    // register the node it wrote through.
    value.register_cycle_candidate();
}

/// The fields storage behind an object value.
fn object_fields_of(value: &Value) -> Shared<Fields> {
    match value.kind() {
        ValueKind::Object(object) => object.fields,
        other => panic!("expected an object, got {other:?}"),
    }
}

/// Writes an object field through the map the object already owns, the object
/// counterpart of [`force_insert`].
fn force_insert_object(value: &Value, name: &str, item: Value) {
    let fields = Shared::as_ptr(&object_fields_of(value)) as *mut Fields;
    // SAFETY: the same single-threaded, unborrowed-map argument as
    // [`force_insert`]; objects are built the same way and need the same escape
    // hatch to form a cycle the language surface copies away.
    unsafe {
        (*fields).insert(name.to_string(), item);
    }
    value.register_cycle_candidate();
}

/// A function value carrying an `lru_cache` memory of `capacity` entries.
fn function_with_cache(name: &str, capacity: usize) -> Value {
    let body = Arc::new(Vec::<Stmt>::new());
    Value::Function(Box::new(
        FunctionValue::new(
            name.to_string(),
            Vec::new(),
            FunctionBody::Statements(body),
            Arc::new(Vec::new()),
        )
        .with_cache(capacity),
    ))
}

/// The function payload behind a function value.
fn function_of(value: &Value) -> FunctionValue {
    match value.kind() {
        ValueKind::Function(function) => *function,
        other => panic!("expected a function, got {other:?}"),
    }
}

/// Two records whose field maps point at each other.
fn two_record_cycle() -> (Value, Value, SharedWeak<Fields>, SharedWeak<Fields>) {
    let a = Value::record(Fields::new());
    let b = Value::record(Fields::new());
    let watch_a = Shared::downgrade(&fields_of(&a));
    let watch_b = Shared::downgrade(&fields_of(&b));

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
fn deep_cycle(depth: usize) -> (Value, SharedWeak<Fields>) {
    let mut root = Value::record(Fields::new());
    let bottom_watch = Shared::downgrade(&fields_of(&root));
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
        let next = match &mut *value.kind_mut() {
            ValueKind::Record(fields) => {
                Shared::get_mut(fields).and_then(|fields| fields.shift_remove("next"))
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
    let _serial = test_lock();
    let (record, watch) = self_cycle();
    drop(record);

    collect_cycles();

    assert!(
        watch.upgrade().is_none(),
        "the self-cycle's field storage must be freed, not left alive by its own reference"
    );
}

#[test]
fn edge_cycle_created_on_a_finished_thread_is_collected() {
    let _serial = test_lock();
    // Build the cycle on a short-lived thread and move the value to this one.
    // The creating thread's registry must survive its exit, or this thread's
    // collector would have no handle to the node and the cycle would leak.
    let record = std::thread::spawn(|| self_cycle().0)
        .join()
        .expect("the creating thread should finish");
    let watch = Shared::downgrade(&fields_of(&record));
    drop(record);

    collect_cycles();

    assert!(
        watch.upgrade().is_none(),
        "a cycle created on a thread that has since exited must still be collected"
    );
}

#[test]
fn edge_cycle_orphaned_on_a_finished_thread_is_collected() {
    let _serial = test_lock();
    // The cycle is garbage before the creating thread exits (its only outside
    // handle is dropped on that thread), but no collection has run. The
    // registry left behind must still be scanned by this thread's collector.
    let watch = std::thread::spawn(|| {
        let (record, watch) = self_cycle();
        drop(record);
        watch
    })
    .join()
    .expect("the creating thread should finish");

    assert!(
        watch.upgrade().is_some(),
        "the orphaned cycle must stay alive until a collector runs"
    );

    collect_cycles();

    assert!(
        watch.upgrade().is_none(),
        "a cycle orphaned on a thread that has since exited must still be collected"
    );
}

#[test]
#[should_panic(expected = "cycle storage is gone")]
fn edge_collected_cycle_from_a_finished_thread_cannot_be_upgraded() {
    let _serial = test_lock();
    let record = std::thread::spawn(|| self_cycle().0)
        .join()
        .expect("the creating thread should finish");
    let watch = Shared::downgrade(&fields_of(&record));
    drop(record);

    collect_cycles();

    let _revived = watch.upgrade().expect("cycle storage is gone");
}

#[test]
fn edge_two_record_cycle_is_reclaimed() {
    let _serial = test_lock();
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

/// Builds garbage `a` and `d` that each point into a `b <-> c` ring and are
/// pointed at back by it, then drops every local. All four records are still
/// alive only because they form one garbage graph.
///
/// Clearing `a` and `d` first removes `a -> b` and `d -> c`, lowering `b` and
/// `c` below the counts measured at snapshot time. The re-check before clearing
/// must treat that lower count as still garbage, not as a sign of a new outside
/// handle.
fn garbage_behind_an_earlier_cleared_node() -> [SharedWeak<Fields>; 4] {
    let a = Value::record(Fields::new());
    let d = Value::record(Fields::new());
    let b = Value::record(Fields::new());
    let c = Value::record(Fields::new());
    let watch_a = Shared::downgrade(&fields_of(&a));
    let watch_d = Shared::downgrade(&fields_of(&d));
    let watch_b = Shared::downgrade(&fields_of(&b));
    let watch_c = Shared::downgrade(&fields_of(&c));

    force_insert(&a, "next", b.clone());
    force_insert(&d, "next", c.clone());
    force_insert(&b, "next", c.clone());
    force_insert(&c, "next", b.clone());
    force_insert(&b, "prev", a.clone());
    force_insert(&c, "prev", d.clone());

    drop(a);
    drop(d);
    drop(b);
    drop(c);

    [watch_a, watch_d, watch_b, watch_c]
}

#[test]
fn edge_garbage_node_behind_an_earlier_cleared_node_is_still_reclaimed() {
    let _serial = test_lock();
    let [watch_a, watch_d, watch_b, watch_c] = garbage_behind_an_earlier_cleared_node();

    collect_cycles();

    for (label, watch) in [
        ("a", &watch_a),
        ("d", &watch_d),
        ("b", &watch_b),
        ("c", &watch_c),
    ] {
        assert!(
            watch.upgrade().is_none(),
            "garbage record {label} must be reclaimed even when an earlier \
             garbage node's edges were cleared before its own re-check"
        );
    }
}

#[test]
#[should_panic(expected = "cycle storage is gone")]
fn edge_garbage_node_behind_an_earlier_cleared_node_cannot_be_upgraded() {
    let _serial = test_lock();
    let [_, _, watch_b, _] = garbage_behind_an_earlier_cleared_node();

    collect_cycles();

    let _revived = watch_b.upgrade().expect("cycle storage is gone");
}

#[test]
fn edge_deep_cycle_is_reclaimed_without_recursion() {
    let _serial = test_lock();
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
    let _serial = test_lock();
    use std::collections::HashMap;

    use redblue::Vm;

    let (record, watch) = self_cycle();
    let mut globals = HashMap::new();
    globals.insert("leaked".to_string(), record);

    let mut vm = Vm::new();
    vm.observe_bindings(&[], &globals);
    // The VM keeps its own copy; this one is the last handle outside it.
    drop(globals);

    let tokens = redblue::lexer::Lexer::tokenize("say \"collected\"\nset leaked to nothing\n")
        .expect("source lexes");
    let program = redblue::parser::parse(tokens).expect("source parses");
    vm.run(&program).expect("the program should run");

    assert_eq!(
        vm.take_output(),
        vec!["collected".to_string()],
        "the program must run and answer with what it said"
    );
    assert!(
        watch.upgrade().is_none(),
        "the interpreter's end-of-run collection must free a cycle whose only binding was reassigned"
    );
}

#[test]
fn edge_cycle_rooted_only_in_an_unshared_list_is_collected_at_run_end() {
    let _serial = test_lock();
    use std::collections::HashMap;

    use redblue::Vm;

    // The record's only outside root is a list that itself has no other
    // binding. Releasing the list marks the end-of-run pass in O(1) for any
    // cycle-capable container; plain `Drop` would otherwise decrement the
    // shared record unobserved and leak the cycle until an explicit collection.
    let (record, watch) = self_cycle();
    let boxed = Value::list(vec![record]);
    let mut globals = HashMap::new();
    globals.insert("box".to_string(), boxed);

    let mut vm = Vm::new();
    vm.observe_bindings(&[], &globals);
    drop(globals);

    let tokens = redblue::lexer::Lexer::tokenize("say \"collected\"\nset box to nothing\n")
        .expect("source lexes");
    let program = redblue::parser::parse(tokens).expect("source parses");
    vm.run(&program).expect("the program should run");

    assert_eq!(
        vm.take_output(),
        vec!["collected".to_string()],
        "the program must run and answer with what it said"
    );
    assert!(
        watch.upgrade().is_none(),
        "a cycle rooted only in an unshared list must be reclaimed by the end-of-run pass"
    );
}

#[test]
fn edge_cycle_rooted_only_in_an_unshared_record_is_collected_at_run_end() {
    let _serial = test_lock();
    use std::collections::HashMap;

    use redblue::Vm;

    // A record, not a list, is the cycle's only outside root. Releasing any
    // cycle-capable container must mark the end-of-run pass, because a plain
    // `Drop` of the unshared record never observes the shared descendant.
    let (record, watch) = self_cycle();
    let mut outer = Value::record(Fields::new());
    assert!(outer.set_field("inner", record));
    let mut globals = HashMap::new();
    globals.insert("box".to_string(), outer);

    let mut vm = Vm::new();
    vm.observe_bindings(&[], &globals);
    drop(globals);

    let tokens = redblue::lexer::Lexer::tokenize("say \"collected\"\nset box to nothing\n")
        .expect("source lexes");
    let program = redblue::parser::parse(tokens).expect("source parses");
    vm.run(&program).expect("the program should run");

    assert_eq!(
        vm.take_output(),
        vec!["collected".to_string()],
        "the program must run and answer with what it said"
    );
    assert!(
        watch.upgrade().is_none(),
        "a cycle rooted only in an unshared record must be reclaimed by the end-of-run pass"
    );
}

#[test]
#[should_panic(expected = "cycle storage is gone")]
fn edge_cycle_rooted_only_in_an_unshared_list_cannot_be_revived() {
    let _serial = test_lock();
    use std::collections::HashMap;

    use redblue::Vm;

    // Failure assertion for the record above: after the end-of-run pass the
    // cycle's storage must be gone, not merely unreachable.
    let (record, watch) = self_cycle();
    let mut globals = HashMap::new();
    globals.insert("box".to_string(), Value::list(vec![record]));

    let mut vm = Vm::new();
    vm.observe_bindings(&[], &globals);
    drop(globals);

    let tokens = redblue::lexer::Lexer::tokenize("say \"collected\"\nset box to nothing\n")
        .expect("source lexes");
    let program = redblue::parser::parse(tokens).expect("source parses");
    vm.run(&program).expect("the program should run");

    assert_eq!(
        vm.take_output(),
        vec!["collected".to_string()],
        "the program must run and answer with what it said"
    );
    let _revived = watch.upgrade().expect("cycle storage is gone");
}

#[test]
fn edge_deeply_nested_acyclic_chain_is_walked_without_recursion() {
    let _serial = test_lock();
    let depth = 20_000;
    let mut root = Value::record(Fields::new());
    let watch = Shared::downgrade(&fields_of(&root));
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
    let _serial = test_lock();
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
    let _serial = test_lock();
    let (cycle, cycle_watch) = self_cycle();

    let mut shared = Shared::new(Fields::new());
    Shared::get_mut(&mut shared)
        .expect("the shared field map is unique before the records are built")
        .insert("cycle".to_string(), cycle.clone());
    let shared_watch = Shared::downgrade(&shared);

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
    let _serial = test_lock();
    let (cycle, cycle_watch) = self_cycle();

    let items = Shared::new(vec![cycle.clone(), Value::Number(1.0), Value::Number(2.0)]);
    let list_watch = Shared::downgrade(&items);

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
    let _serial = test_lock();
    let value = Value::record(Fields::new());
    let watch = Shared::downgrade(&fields_of(&value));

    // The record is the entire graph: it has no edges, so collection has
    // nothing to break. Holding the only outside handle across the call makes
    // the test exercise the no-op path instead of observing a record that
    // reference counting already freed.
    collect_cycles();

    let live = watch
        .upgrade()
        .expect("an edge-free record held by the caller must survive collection");
    assert!(
        live.is_empty(),
        "collection must not add or remove fields on an edge-free record"
    );
    drop(live);

    drop(value);
    assert!(
        watch.upgrade().is_none(),
        "reference counting alone frees the edge-free record after its last handle drops"
    );
}

#[test]
#[should_panic(expected = "cycle storage is gone")]
fn edge_collected_cycle_cannot_be_upgraded() {
    let _serial = test_lock();
    let (record, watch) = self_cycle();
    drop(record);
    collect_cycles();

    // Failure assertion: a collected cycle has no storage left to upgrade to.
    let _revived = watch.upgrade().expect("cycle storage is gone");
}

#[test]
fn edge_direct_self_field_cycle_is_reclaimed() {
    let _serial = test_lock();
    let record = Value::record(Fields::new());
    let watch = Shared::downgrade(&fields_of(&record));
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
    let _serial = test_lock();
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
    let _serial = test_lock();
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
    let _serial = test_lock();
    let (record, watch) = self_cycle();
    drop(record);
    collect_cycles();
    // Collection must be idempotent: a second pass may not revive the cycle.
    collect_cycles();

    let _revived = watch.upgrade().expect("cycle storage is gone");
}

#[test]
fn edge_three_record_ring_is_reclaimed() {
    let _serial = test_lock();
    let a = Value::record(Fields::new());
    let b = Value::record(Fields::new());
    let c = Value::record(Fields::new());
    let watch_a = Shared::downgrade(&fields_of(&a));
    let watch_b = Shared::downgrade(&fields_of(&b));
    let watch_c = Shared::downgrade(&fields_of(&c));

    force_insert(&a, "next", b.clone());
    force_insert(&b, "next", c.clone());
    force_insert(&c, "next", a.clone());

    drop(a);
    drop(b);
    drop(c);
    collect_cycles();

    for (label, watch) in [("a", &watch_a), ("b", &watch_b), ("c", &watch_c)] {
        assert!(
            watch.upgrade().is_none(),
            "the {label} record in a three-record ring must be reclaimed"
        );
    }
}

#[test]
fn edge_cycle_through_a_list_field_is_reclaimed() {
    let _serial = test_lock();
    let record = Value::record(Fields::new());
    let watch = Shared::downgrade(&fields_of(&record));

    force_insert(&record, "items", Value::list(vec![record.clone()]));

    drop(record);
    collect_cycles();

    assert!(
        watch.upgrade().is_none(),
        "a record held only by a list it owns must be reclaimed by the collector"
    );
}

#[test]
#[should_panic(expected = "cycle storage is gone")]
fn edge_collected_two_record_cycle_cannot_be_upgraded() {
    let _serial = test_lock();
    let (a, b, watch_a, _watch_b) = two_record_cycle();
    drop(a);
    drop(b);
    collect_cycles();

    let _revived = watch_a.upgrade().expect("cycle storage is gone");
}

#[test]
fn edge_object_self_cycle_is_reclaimed() {
    let _serial = test_lock();
    let object = Value::object("Node".to_string(), Fields::new());
    let watch = Shared::downgrade(&object_fields_of(&object));
    force_insert_object(&object, "self", object.clone());

    drop(object);
    collect_cycles();

    assert!(
        watch.upgrade().is_none(),
        "an object whose field holds itself must be reclaimed, not leaked"
    );
}

#[test]
fn edge_two_object_cycle_is_reclaimed() {
    let _serial = test_lock();
    let a = Value::object("Node".to_string(), Fields::new());
    let b = Value::object("Node".to_string(), Fields::new());
    let watch_a = Shared::downgrade(&object_fields_of(&a));
    let watch_b = Shared::downgrade(&object_fields_of(&b));

    force_insert_object(&a, "peer", b.clone());
    force_insert_object(&b, "peer", a.clone());

    drop(a);
    drop(b);
    collect_cycles();

    assert!(
        watch_a.upgrade().is_none(),
        "the first object in a two-object cycle must be freed"
    );
    assert!(
        watch_b.upgrade().is_none(),
        "the second object in a two-object cycle must be freed"
    );
}

#[test]
fn edge_function_cache_answer_cycle_is_reclaimed() {
    let _serial = test_lock();
    let function = function_with_cache("memo", 4);

    // The memoised answer is a heap list that points back at the function, so
    // the only cycle edge out of the function runs through its cache. Ignoring
    // the cache would leave the function externally "rooted" by its own answer.
    let items = Shared::new(vec![
        function.clone(),
        Value::Number(1.0),
        Value::Number(2.0),
    ]);
    let list_watch = Shared::downgrade(&items);
    let answer = Value::List(items.clone());
    function_of(&function).remember(&[], answer.clone());

    drop(answer);
    drop(function);
    drop(items);

    collect_cycles();

    assert!(
        list_watch.upgrade().is_none(),
        "a cycle closed through a memoised answer must be reclaimed, freeing the cached answer's list storage"
    );
}

#[test]
fn clearing_a_garbage_shared_map_does_not_reach_a_live_node() {
    let _serial = test_lock();
    let mut shared = Shared::new(Fields::new());
    Shared::get_mut(&mut shared)
        .expect("the shared field map is unique before the nodes are built")
        .insert("keep".to_string(), Value::Number(42.0));
    let shared_watch = Shared::downgrade(&shared);

    // `live` and `garbage` are two nodes over one field map. `garbage` is held
    // only from a garbage self-cycle, so trial deletion clears it, but the map
    // it clears is the same allocation `live` still reads.
    let live = Value::Record(shared.clone());
    let garbage = Value::Record(shared.clone());
    drop(shared);

    let mut holder = Value::record(Fields::new());
    let holder_watch = Shared::downgrade(&fields_of(&holder));
    force_insert(&holder, "garbage", garbage.clone());
    add_self_capture(&mut holder, "holder");
    drop(garbage);
    drop(holder);

    collect_cycles();

    assert!(
        holder_watch.upgrade().is_none(),
        "the holder self-cycle must be collected"
    );
    assert_eq!(
        fields_of(&live).get("keep"),
        Some(&Value::Number(42.0)),
        "clearing a garbage node's shared field map must copy on write, never wipe the live node's fields"
    );
    assert!(
        shared_watch.upgrade().is_some(),
        "the live node still owns the shared field map after collection"
    );
}

#[test]
fn externally_held_container_keeps_its_cycle_value_alive() {
    let _serial = test_lock();

    // A host keeps the field map itself, so it can read whatever the map holds
    // even after every record that used the map is gone.
    let mut value = Value::record(Fields::new());
    assert!(value.set_field("keep", Value::Number(42.0)));
    let value_watch = Shared::downgrade(&fields_of(&value));

    let mut shared = Shared::new(Fields::new());
    Shared::get_mut(&mut shared)
        .expect("the shared field map is unique before the records are built")
        .insert("value".to_string(), value.clone());
    let host = shared.clone();
    let garbage = Value::Record(shared.clone());
    drop(shared);
    drop(value);

    // The garbage record shares the host's map, so the collector sees the map
    // through a node it is about to clear. Counting that node's edge as
    // internal must not let it clear the value the host still reaches.
    let mut holder = Value::record(Fields::new());
    let holder_watch = Shared::downgrade(&fields_of(&holder));
    force_insert(&holder, "garbage", garbage.clone());
    add_self_capture(&mut holder, "holder");
    drop(garbage);
    drop(holder);

    collect_cycles();

    assert!(
        holder_watch.upgrade().is_none(),
        "the garbage record's own cycle must still be collected"
    );
    assert!(
        value_watch.upgrade().is_some(),
        "a value reachable through the host's container must survive collection"
    );
    let kept = host
        .get("value")
        .expect("the host's field map still holds the value");
    assert_eq!(
        fields_of(kept).get("keep"),
        Some(&Value::Number(42.0)),
        "the collector must not clear fields of a value the host's container still reaches"
    );

    drop(host);
    collect_cycles();
    assert!(
        value_watch.upgrade().is_none(),
        "once the host releases the container, the value's storage must be freed"
    );
}

#[test]
fn edge_a_cycle_shared_with_a_live_thread_is_not_collected_or_cleared() {
    let _serial = test_lock();
    let (record, watch) = self_cycle();

    // A second live handle on the same node, owned by another thread that keeps
    // reading it. The collector runs on this thread at the same time.
    let shared = record.clone();
    let reading = Arc::new(Barrier::new(2));
    let finished = Arc::new(Barrier::new(2));
    let reader = {
        let reading = Arc::clone(&reading);
        let finished = Arc::clone(&finished);
        std::thread::spawn(move || {
            reading.wait();
            for _ in 0..10_000 {
                match shared.kind() {
                    ValueKind::Record(fields) => {
                        assert!(
                            fields.contains_key("self"),
                            "a live node's fields must stay intact while another thread collects"
                        );
                    }
                    other => panic!("expected a record, got {other:?}"),
                }
            }
            finished.wait();
        })
    };

    reading.wait();
    // The reader's clone is now the only outside handle. Drop this thread's
    // handle before collecting, or the root test would see it and keep the
    // node alive regardless of the reader.
    drop(record);
    for _ in 0..100 {
        collect_cycles();
    }
    assert!(
        watch.upgrade().is_some(),
        "a cycle-capable value held by another live thread must not be collected"
    );
    finished.wait();
    reader.join().expect("the reader thread should finish");

    collect_cycles();
    assert!(
        watch.upgrade().is_none(),
        "the cycle must be reclaimed once its last outside handle drops"
    );
}
