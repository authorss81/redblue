//! Phase 342 — MEM-001 Layer 2: thread-local non-atomic reference counting,
//! Send-boundary promotion and Perceus/FBIP uniqueness reuse.
//!
//! The first test proves a single-threaded heap value performs zero shared
//! atomic read-modify-write operations on clone/drop while the local fast-path
//! counter advances, with a promoted handle as the positive control. The
//! remaining tests cover recursive promotion at Send boundaries, cross-thread
//! channel/parallel cleanup under the leak verifier, in-place List/Record/
//! Object/Text transformations with copy-on-write aliases, and explicit failure
//! diagnostics for out-of-bounds and type-mismatched reuse operations.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

use redblue::intrusive::{
    local_rc_fast_path_operations, rc_promotion_operations, reset_local_rc_fast_path_operations,
    shared_rc_atomic_operations, Shared, TYPE_LIST,
};
use redblue::{
    buffered_purple_addresses, collect_cycles, purple_root_address, run_isolated_in,
    thread_purple_roots_buffered, Error, Fields, LeakVerification, Span, Value, ValueKind,
};

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static TRACK_THIS_THREAD: Cell<bool> = const { Cell::new(false) };
}

struct CountingAllocator;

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

fn serial() -> redblue::CycleTestLock {
    redblue::cycle_test_lock()
}

/// Creates a live record on a finished worker thread so its write-buffered
/// purple root is flushed to the shared handoff queue, returning the value and
/// its heap address. The sentinel stays alive until the caller drops it, so its
/// address remains stable for buffer-presence assertions.
fn shared_live_sentinel() -> (Value, usize) {
    let sentinel = std::thread::spawn(|| {
        let mut record = Value::record(Fields::new());
        assert!(
            record.set_field("mark", Value::Number(1.0)),
            "the sentinel record must accept its field write"
        );
        record
    })
    .join()
    .expect("the sentinel thread should finish");
    let address = purple_root_address(&sentinel).expect("heap value");
    (sentinel, address)
}

struct TrackGuard;

impl Drop for TrackGuard {
    fn drop(&mut self) {
        TRACK_THIS_THREAD.with(|flag| flag.set(false));
    }
}

/// Counts allocations performed by this thread while `f` runs.
fn measure_allocations<R>(f: impl FnOnce() -> R) -> (R, usize) {
    let before = ALLOCATIONS.load(Ordering::SeqCst);
    TRACK_THIS_THREAD.with(|flag| flag.set(true));
    let guard = TrackGuard;
    let result = f();
    drop(guard);
    let after = ALLOCATIONS.load(Ordering::SeqCst);
    (result, after - before)
}

fn list_items(value: &Value) -> Vec<Value> {
    match value.kind() {
        ValueKind::List(items) => items.to_vec(),
        other => panic!("expected a list, got {other:?}"),
    }
}

fn numbers(value: &Value) -> Vec<f64> {
    list_items(value)
        .into_iter()
        .map(|item| match item.kind() {
            ValueKind::Number(number) => number,
            other => panic!("expected a number, got {other:?}"),
        })
        .collect()
}

fn text_value(value: &Value) -> String {
    match value.kind() {
        ValueKind::Text(text) => text.as_str().to_string(),
        other => panic!("expected text, got {other:?}"),
    }
}

fn record_field(value: &Value, name: &str) -> Option<Value> {
    match value.kind() {
        ValueKind::Record(fields) => fields.get(name).cloned(),
        other => panic!("expected a record, got {other:?}"),
    }
}

fn object_field(value: &Value, name: &str) -> Option<Value> {
    match value.kind() {
        ValueKind::Object(object) => object.fields.get(name).cloned(),
        other => panic!("expected an object, got {other:?}"),
    }
}

fn number_of(value: Option<Value>) -> f64 {
    match value.map(|value| value.kind()) {
        Some(ValueKind::Number(number)) => number,
        other => panic!("expected a numeric field, got {other:?}"),
    }
}

/// Writes a field through the map a record already owns, the test-only escape
/// hatch used to build a real cycle on a Value node and register it.
fn force_insert_field(value: &Value, name: &str, item: Value) {
    let fields = match value.kind() {
        ValueKind::Record(fields) => fields,
        other => panic!("expected a record, got {other:?}"),
    };
    let pointer = Shared::as_ptr(&fields) as *mut Fields;
    // SAFETY: the test owns the only live handle and does not hold a borrow of
    // the map across the insertion.
    unsafe {
        (*pointer).insert(name.to_string(), item);
    }
    value.register_cycle_candidate();
}

/// Runs `source` on the named engine, dropping the VM and returned value before
/// returning so a leak-verifier window observes the whole run's cleanup.
fn run_engine(source: &str, engine: &str) -> Result<(), Error> {
    let tokens = redblue::lexer::Lexer::tokenize(source)?;
    let ast = redblue::parser::parse(tokens)?;
    let root = Path::new(".");
    match engine {
        "walker" => {
            let (mut vm, result) = run_isolated_in(&ast, root);
            let _ = vm.take_output();
            let outcome = result.map(|_| ());
            drop(vm);
            outcome
        }
        "bytecode" => {
            let chunk = redblue::bytecode::compile_program(&ast)?;
            let mut vm = redblue::bytecode::vm::BytecodeVm::new_in(root);
            vm.set_echo(false);
            let outcome = vm.run(&chunk).map(|_| ());
            let _ = vm.take_output();
            drop(vm);
            outcome
        }
        other => panic!("unknown engine {other}"),
    }
}

fn warm_cycle_registry_and_mutation_log() {
    let mut dummy = Value::record(Fields::from([("v".to_string(), Value::Number(0.0))]));
    for step in 0..96 {
        assert!(dummy.set_field("v", Value::Number(step as f64)));
    }
    drop(dummy);
}

#[test]
fn edge_local_heap_clone_and_drop_perform_zero_shared_atomic_operations() {
    let _guard = serial();
    let shared_before = shared_rc_atomic_operations();
    let promotions_before = rc_promotion_operations();
    reset_local_rc_fast_path_operations();

    let record = Value::record(Fields::from([("value".to_string(), Value::Number(7.0))]));
    let list = Value::list(vec![
        Value::Number(1.0),
        record.clone(),
        Value::Text("local text"),
    ]);
    let text = Value::Text("a local heap text node that is cloned and dropped");
    let object = Value::object(
        "LocalThing".to_string(),
        Fields::from([("x".to_string(), Value::Number(1.0))]),
    );

    for _ in 0..128 {
        let list_clone = list.clone();
        let record_clone = record.clone();
        let text_clone = text.clone();
        let object_clone = object.clone();
        assert_eq!(list_clone.heap_identity(), list.heap_identity());
        assert_eq!(record_clone.heap_identity(), record.heap_identity());
        assert_eq!(text_clone.heap_identity(), text.heap_identity());
        assert_eq!(object_clone.heap_identity(), object.heap_identity());
        drop(list_clone);
        drop(record_clone);
        drop(text_clone);
        drop(object_clone);
    }

    assert!(
        list_items(&list).len() == 3,
        "local clones must leave the original list intact"
    );
    assert_eq!(number_of(record_field(&record, "value")), 7.0);
    assert!(text_value(&text).contains("local heap text"));
    assert_eq!(number_of(object_field(&object, "x")), 1.0);
    drop(list);
    drop(record);
    drop(text);
    drop(object);

    let shared_after = shared_rc_atomic_operations();
    let promotions_after = rc_promotion_operations();
    let local_ops = local_rc_fast_path_operations();

    assert_eq!(
        shared_after, shared_before,
        "single-thread heap clone/drop must perform zero shared atomic RMW operations"
    );
    assert_eq!(
        promotions_after, promotions_before,
        "single-thread use must not promote any local header"
    );
    assert!(
        local_ops > 0,
        "the local fast-path counter must advance, proving the zero-atomic result is not a disabled path"
    );

    // Positive control: after promotion, clone and drop must use shared atomic
    // RMW operations and increment the process-wide shared counter.
    let promoted = Value::Text("promoted positive control");
    promoted.promote_for_send();
    let before_shared_control = shared_rc_atomic_operations();
    let promoted_clone = promoted.clone();
    drop(promoted_clone);
    let after_shared_control = shared_rc_atomic_operations();
    assert!(
        after_shared_control > before_shared_control,
        "a promoted handle's clone/drop must increment the shared atomic counter"
    );
    drop(promoted);
}

#[test]
fn edge_send_boundary_promotes_entire_nested_graph_and_is_idempotent() {
    let _guard = serial();
    let nested_list = Value::list(vec![
        Value::Text("one"),
        Value::Text("two"),
        Value::Number(3.0),
    ]);
    let nested_record = Value::record(Fields::from([
        ("list".to_string(), nested_list),
        ("label".to_string(), Value::Text("inner")),
    ]));
    let nested_object = Value::object(
        "NestedObject".to_string(),
        Fields::from([("count".to_string(), Value::Number(4.0))]),
    );
    let mut outer_fields = Fields::new();
    outer_fields.insert("record".to_string(), nested_record);
    outer_fields.insert("object".to_string(), nested_object);
    let outer = Value::record(outer_fields);

    let promotions_before = rc_promotion_operations();
    outer.promote_for_send();
    let first_promotions = rc_promotion_operations() - promotions_before;
    assert!(
        first_promotions >= 5,
        "promotion must walk the outer node, record storage, object storage and nested graph, got {first_promotions} promotions"
    );

    // The explicit Send boundary promotion is idempotent: a second pass finds
    // every header already in shared mode and performs no further promotions.
    let second_before = rc_promotion_operations();
    outer.promote_for_send();
    assert_eq!(
        rc_promotion_operations(),
        second_before,
        "promoting an already-promoted graph must be a no-op"
    );

    let shared_before = shared_rc_atomic_operations();
    let clone = outer.clone();
    drop(clone);
    assert!(
        shared_rc_atomic_operations() > shared_before,
        "clone/drop of the promoted graph must use shared atomic operations"
    );

    let transferred = outer.clone();
    let joined = std::thread::spawn(move || {
        let mut transferred = transferred;
        assert_eq!(
            number_of(record_field(&transferred, "object").and_then(|value| {
                match value.kind() {
                    ValueKind::Object(object) => object.fields.get("count").cloned(),
                    _ => None,
                }
            })),
            4.0
        );
        // The parent still owns a handle, so this write must copy rather than
        // mutate the shared graph observed by the parent thread.
        assert!(transferred.set_field("worker_only", Value::Number(9.0)));
        assert_eq!(number_of(record_field(&transferred, "worker_only")), 9.0);
    })
    .join();
    assert!(joined.is_ok(), "worker thread must not panic");
    assert!(
        record_field(&outer, "worker_only").is_none(),
        "a worker's copy-on-write field write must not reach the parent's value"
    );
    assert_eq!(
        number_of(
            record_field(&outer, "object").and_then(|value| match value.kind() {
                ValueKind::Object(object) => object.fields.get("count").cloned(),
                _ => None,
            })
        ),
        4.0
    );
    drop(outer);
}

#[test]
fn edge_promote_for_send_handles_self_and_mutual_cycles_idempotently() {
    let _guard = serial();

    // One-node self cycle: the record's field holds a strong handle back to the
    // same node. Promotion must not recurse forever or lose the edge.
    let record = Value::record(Fields::from([
        ("label".to_string(), Value::Text("self-cycle")),
        ("value".to_string(), Value::Number(42.0)),
    ]));
    let identity = record.heap_identity().expect("record has a heap node");
    let fields_watch = match record.kind() {
        ValueKind::Record(fields) => Shared::downgrade(&fields),
        other => panic!("expected a record, got {other:?}"),
    };
    force_insert_field(&record, "self", record.clone());

    let promotions_before = rc_promotion_operations();
    record.promote_for_send();
    assert!(
        rc_promotion_operations() > promotions_before,
        "promoting a self cycle must promote its heap node and field storage"
    );
    let self_edge = record_field(&record, "self").expect("the self edge must survive promotion");
    assert_eq!(
        self_edge.heap_identity(),
        Some(identity),
        "promotion must keep the cycle pointing at the same node"
    );
    assert_eq!(number_of(record_field(&self_edge, "value")), 42.0);
    assert_eq!(
        text_value(
            &record_field(&self_edge, "label").expect("label survives promotion through the cycle")
        ),
        "self-cycle"
    );

    let second_before = rc_promotion_operations();
    record.promote_for_send();
    assert_eq!(
        rc_promotion_operations(),
        second_before,
        "promoting an already-promoted self cycle must be idempotent"
    );
    assert!(
        fields_watch.upgrade().is_some(),
        "the self cycle must stay live while its outside binding exists"
    );
    drop(self_edge);
    drop(record);
    collect_cycles();
    assert!(
        fields_watch.upgrade().is_none(),
        "an unreachable promoted self cycle must be reclaimed by collection"
    );

    // Two-node mutual cycle: A -> B -> A.
    let a = Value::record(Fields::from([(
        "name".to_string(),
        Value::Text("a".to_string()),
    )]));
    let b = Value::record(Fields::from([(
        "name".to_string(),
        Value::Text("b".to_string()),
    )]));
    let a_id = a.heap_identity().expect("a has a heap node");
    let b_id = b.heap_identity().expect("b has a heap node");
    let a_watch = match a.kind() {
        ValueKind::Record(fields) => Shared::downgrade(&fields),
        other => panic!("expected a record, got {other:?}"),
    };
    let b_watch = match b.kind() {
        ValueKind::Record(fields) => Shared::downgrade(&fields),
        other => panic!("expected a record, got {other:?}"),
    };
    force_insert_field(&a, "peer", b.clone());
    force_insert_field(&b, "peer", a.clone());

    let mutual_before = rc_promotion_operations();
    a.promote_for_send();
    assert!(
        rc_promotion_operations() - mutual_before >= 2,
        "mutual-cycle promotion must visit both nodes, promoted {}",
        rc_promotion_operations() - mutual_before
    );
    let b_from_a = record_field(&a, "peer").expect("A -> B survives promotion");
    let a_from_b = record_field(&b_from_a, "peer").expect("B -> A survives promotion");
    assert_eq!(b_from_a.heap_identity(), Some(b_id));
    assert_eq!(a_from_b.heap_identity(), Some(a_id));
    assert_eq!(
        text_value(&record_field(&b, "name").expect("B keeps its field")),
        "b"
    );

    let mutual_second = rc_promotion_operations();
    a.promote_for_send();
    assert_eq!(
        rc_promotion_operations(),
        mutual_second,
        "a second promotion pass over a mutual cycle must be a no-op"
    );
    assert!(a_watch.upgrade().is_some() && b_watch.upgrade().is_some());
    drop(b_from_a);
    drop(a_from_b);
    drop(a);
    drop(b);
    collect_cycles();
    assert!(
        a_watch.upgrade().is_none() && b_watch.upgrade().is_none(),
        "an unreachable promoted mutual cycle must be reclaimed by collection"
    );
}

#[test]
fn edge_cross_thread_channel_and_parallel_stress_has_zero_leaks() {
    let _guard = serial();
    let verification = LeakVerification::start().expect("leak verifier window should open");

    let source = r#"
set jobs to new channel
set results to new channel
to producer()
  send { name: "worker", scores: [1, 2, 3, 4, 5], note: "phase342" } to jobs
  give back "produced"
end
to consumer()
  set payload to receive from jobs
  set doubled to map(payload.scores, to (x) give back x * 2 end)
  send { name: payload.name + "!", scores: doubled } to results
  give back "consumed"
end
set outcomes to parallel.run([producer, consumer])
set received to receive from results
say outcomes[0] + "/" + outcomes[1]
say received.name
say to_text(length(received.scores))
say to_text(received.scores[4])
"#;

    for engine in ["walker", "bytecode"] {
        let outcome = run_engine(source, engine);
        assert!(
            outcome.is_ok(),
            "{engine} cross-thread channel/parallel program failed: {outcome:?}"
        );
    }

    // Single-thread stress over unique and shared containers, string builders
    // and nested records, dropping every value before closing the window.
    for round in 0..64 {
        let mut record = Value::record(Fields::from([
            ("round".to_string(), Value::Number(round as f64)),
            (
                "items".to_string(),
                Value::list((0..8).map(|n| Value::Number((round + n) as f64)).collect()),
            ),
        ]));
        let shared = record.clone();
        assert!(record.set_field("round", Value::Number((round * 2) as f64)));
        assert_eq!(
            number_of(record_field(&shared, "round")),
            round as f64,
            "shared alias must keep its snapshot after copy-on-write"
        );
        let mapped = Value::list((0..8).map(|n| Value::Number(n as f64)).collect())
            .into_mapped(|value| match value.kind() {
                ValueKind::Number(number) => Ok(Value::Number(number + 1.0)),
                other => panic!("expected number, got {other:?}"),
            })
            .expect("list mapping should succeed");
        assert_eq!(numbers(&mapped).len(), 8);
        assert_eq!(numbers(&mapped)[0], 1.0);
        let mut text = Value::Text(format!(
            "round-{round}-a long builder string with spare capacity for appends"
        ));
        assert!(text.append_text(" tail"));
        assert!(text_value(&text).ends_with(" tail"));
        assert!(text_value(&text).contains(&format!("round-{round}")));
    }

    collect_cycles();
    let report = verification
        .finish()
        .unwrap_or_else(|report| panic!("phase-342 stress leaked: {}", report.summary()));
    assert_eq!(report.net_live_nodes, 0, "{}", report.summary());
    assert_eq!(report.net_indirect_entries, 0, "{}", report.summary());
    assert_eq!(
        report.net_detached_registry_slots,
        0,
        "{}",
        report.summary()
    );
    assert!(report.is_clean(), "{}", report.summary());
}

#[test]
fn edge_perceus_list_transforms_reuse_unique_node_and_preserve_cow() {
    let _guard = serial();
    let list = Value::list(vec![
        Value::Number(1.0),
        Value::Number(2.0),
        Value::Number(3.0),
        Value::Number(4.0),
    ]);
    let identity = list.heap_identity().expect("list has a heap node");

    let mapped = list
        .into_mapped(|value| match value.kind() {
            ValueKind::Number(number) => Ok(Value::Number(number * 10.0)),
            other => panic!("expected number, got {other:?}"),
        })
        .expect("mapping a unique list succeeds");
    assert_eq!(
        mapped.heap_identity(),
        Some(identity),
        "unique map must keep the same list node"
    );
    assert_eq!(numbers(&mapped), vec![10.0, 20.0, 30.0, 40.0]);

    let filtered = mapped
        .into_filtered(|value| match value.kind() {
            ValueKind::Number(number) => Ok(number >= 30.0),
            other => panic!("expected number, got {other:?}"),
        })
        .expect("filtering a unique list succeeds");
    assert_eq!(
        filtered.heap_identity(),
        Some(identity),
        "unique filter must keep the same list node"
    );
    assert_eq!(numbers(&filtered), vec![30.0, 40.0]);

    let mut mutated = filtered;
    assert!(mutated.append(Value::Number(50.0)));
    assert_eq!(
        mutated.heap_identity(),
        Some(identity),
        "unique list append must keep the same list node"
    );
    mutated
        .set_index(1, Value::Number(99.0))
        .expect("unique in-bounds set_index succeeds");
    assert_eq!(
        mutated.heap_identity(),
        Some(identity),
        "unique set_index must keep the same list node"
    );
    assert_eq!(numbers(&mutated), vec![30.0, 99.0, 50.0]);

    // Empty and singleton edge cases preserve node identity too.
    let empty = Value::list(Vec::new());
    let empty_id = empty.heap_identity().expect("empty list has a heap node");
    let empty_mapped = empty
        .into_mapped(|_| Ok(Value::Nothing()))
        .expect("empty map succeeds without calling the closure");
    assert_eq!(empty_mapped.heap_identity(), Some(empty_id));
    assert!(numbers_or_empty(&empty_mapped).is_empty());
    let empty_filtered = empty_mapped
        .into_filtered(|_| Ok(true))
        .expect("empty filter succeeds without calling the predicate");
    assert_eq!(empty_filtered.heap_identity(), Some(empty_id));

    let singleton = Value::list(vec![Value::Number(5.0)]);
    let singleton_id = singleton.heap_identity().expect("singleton has a node");
    let singleton_mapped = singleton
        .into_mapped(|value| match value.kind() {
            ValueKind::Number(number) => Ok(Value::Number(number + 1.0)),
            other => panic!("expected number, got {other:?}"),
        })
        .expect("singleton map succeeds");
    assert_eq!(singleton_mapped.heap_identity(), Some(singleton_id));
    assert_eq!(numbers(&singleton_mapped), vec![6.0]);

    // Shared handles preserve copy-on-write through every transform.
    let base = Value::list(vec![
        Value::Number(1.0),
        Value::Number(2.0),
        Value::Number(3.0),
    ]);
    let base_id = base.heap_identity().expect("base has a node");

    let mut alias = base.clone();
    alias
        .set_index(0, Value::Number(7.0))
        .expect("shared alias set_index succeeds");
    assert_eq!(numbers(&base), vec![1.0, 2.0, 3.0]);
    assert_eq!(numbers(&alias), vec![7.0, 2.0, 3.0]);
    assert_ne!(alias.heap_identity(), Some(base_id));

    let mut appended_alias = base.clone();
    assert!(appended_alias.append(Value::Number(4.0)));
    assert_eq!(numbers(&base), vec![1.0, 2.0, 3.0]);
    assert_eq!(numbers(&appended_alias), vec![1.0, 2.0, 3.0, 4.0]);
    assert_ne!(appended_alias.heap_identity(), Some(base_id));

    let mapped_alias = base
        .clone()
        .into_mapped(|value| match value.kind() {
            ValueKind::Number(number) => Ok(Value::Number(number * 2.0)),
            other => panic!("expected number, got {other:?}"),
        })
        .expect("shared map succeeds");
    assert_eq!(numbers(&base), vec![1.0, 2.0, 3.0]);
    assert_eq!(numbers(&mapped_alias), vec![2.0, 4.0, 6.0]);
    assert_ne!(mapped_alias.heap_identity(), Some(base_id));

    let filtered_alias = base
        .clone()
        .into_filtered(|value| match value.kind() {
            ValueKind::Number(number) => Ok(number != 2.0),
            other => panic!("expected number, got {other:?}"),
        })
        .expect("shared filter succeeds");
    assert_eq!(numbers(&base), vec![1.0, 2.0, 3.0]);
    assert_eq!(numbers(&filtered_alias), vec![1.0, 3.0]);
    assert_ne!(filtered_alias.heap_identity(), Some(base_id));
}

fn numbers_or_empty(value: &Value) -> Vec<f64> {
    list_items(value)
        .into_iter()
        .map(|item| match item.kind() {
            ValueKind::Number(number) => number,
            other => panic!("expected number, got {other:?}"),
        })
        .collect()
}

#[test]
fn edge_perceus_record_object_and_text_reuse_preserve_cow() {
    let _guard = serial();
    let mut record = Value::record(Fields::from([
        ("count".to_string(), Value::Number(1.0)),
        ("name".to_string(), Value::Text("record")),
    ]));
    let record_id = record.heap_identity().expect("record has a heap node");
    assert!(record.set_field("count", Value::Number(2.0)));
    assert_eq!(
        record.heap_identity(),
        Some(record_id),
        "unique record field update must keep the same node"
    );
    assert_eq!(number_of(record_field(&record, "count")), 2.0);
    assert!(
        record.set_field("new_field", Value::Nothing()),
        "unique record must accept a missing new field"
    );
    assert!(matches!(
        record_field(&record, "new_field").map(|value| value.kind()),
        Some(ValueKind::Nothing)
    ));

    let mut record_alias = record.clone();
    assert!(record_alias.set_field("count", Value::Number(3.0)));
    assert_ne!(
        record_alias.heap_identity(),
        Some(record_id),
        "shared record update must copy before writing"
    );
    assert_eq!(number_of(record_field(&record, "count")), 2.0);
    assert_eq!(number_of(record_field(&record_alias, "count")), 3.0);
    drop(record_alias);
    assert!(record.set_field("count", Value::Number(4.0)));
    assert_eq!(record.heap_identity(), Some(record_id));
    assert_eq!(number_of(record_field(&record, "count")), 4.0);

    let mut object = Value::object(
        "Point".to_string(),
        Fields::from([("x".to_string(), Value::Number(1.0))]),
    );
    let object_id = object.heap_identity().expect("object has a heap node");
    assert!(object.set_field("x", Value::Number(2.0)));
    assert_eq!(
        object.heap_identity(),
        Some(object_id),
        "unique object field update must keep the same node"
    );
    assert_eq!(number_of(object_field(&object, "x")), 2.0);
    assert!(
        object.set_field("label", Value::Text("object label")),
        "unique object must accept a missing new field"
    );
    assert_eq!(
        object_field(&object, "label")
            .as_ref()
            .map(text_value)
            .as_deref(),
        Some("object label")
    );

    let mut object_alias = object.clone();
    assert!(object_alias.set_field("x", Value::Number(8.0)));
    assert_ne!(object_alias.heap_identity(), Some(object_id));
    assert_eq!(number_of(object_field(&object, "x")), 2.0);
    assert_eq!(number_of(object_field(&object_alias, "x")), 8.0);

    let mut text = Value::Text(
        "phase342 text builder starts long enough to live in its heap buffer".to_string(),
    );
    let text_id = text.heap_identity().expect("text has a heap node");
    assert!(text.append_text(" plus appended p"));
    assert_eq!(
        text.heap_identity(),
        Some(text_id),
        "unique text append must keep the same node"
    );
    let right = Value::Text(" plus concatenated q");
    assert!(text.try_concat_text(&right));
    assert_eq!(text.heap_identity(), Some(text_id));
    assert!(text_value(&text).ends_with(" plus appended p plus concatenated q"));

    // Empty, escaped, and multi-byte text must keep the same inline/heap
    // decision and append in place without losing bytes.
    let mut empty_text = Value::Text("");
    let empty_id = empty_text.heap_identity().expect("empty text has a node");
    assert!(empty_text.append_text(""));
    assert!(empty_text.try_concat_text(&Value::Text("")));
    assert_eq!(text_value(&empty_text), "");
    assert_eq!(empty_text.heap_identity(), Some(empty_id));
    assert!(empty_text.append_text("quote\" slash\\ newline\n emoji🙂 漢字 e\u{0301} עברית"));
    assert!(empty_text.try_concat_text(&Value::Text(" trailing")));
    assert_eq!(
        text_value(&empty_text),
        "quote\" slash\\ newline\n emoji🙂 漢字 e\u{0301} עברית trailing"
    );
    assert_eq!(empty_text.heap_identity(), Some(empty_id));

    let mut short = Value::Text("ab");
    let short_id = short.heap_identity().expect("short text has a heap node");
    assert!(short.append_text("cd"));
    assert_eq!(short.heap_identity(), Some(short_id));
    assert_eq!(text_value(&short), "abcd");
    assert!(short.try_concat_text(&Value::Text("ef")));
    assert_eq!(text_value(&short), "abcdef");
    assert_eq!(short.heap_identity(), Some(short_id));

    let original_text = text_value(&text);
    let mut text_alias = text.clone();
    assert!(text_alias.append_text("!"));
    assert_eq!(
        text_value(&text),
        original_text,
        "shared text append must copy before writing"
    );
    assert_ne!(text_alias.heap_identity(), Some(text_id));

    let mut shared_concat = text.clone();
    let shared_before = text_value(&shared_concat);
    assert!(
        !shared_concat.try_concat_text(&right),
        "try_concat_text must refuse to mutate a shared receiver in place"
    );
    assert_eq!(text_value(&shared_concat), shared_before);
}

#[test]
fn failure_perceus_bounds_and_type_mismatches_are_rejected() {
    let _guard = serial();

    let mut number = Value::Number(1.0);
    let type_error = number
        .set_index(0, Value::Number(2.0))
        .expect_err("set_index on a non-list must fail");
    assert!(matches!(type_error, Error::Runtime(..)));
    assert!(
        type_error.to_string().contains("set_index requires a list"),
        "non-list set_index error should name the requirement: {type_error}"
    );

    let mut empty = Value::list(Vec::new());
    let empty_error = empty
        .set_index(0, Value::Number(1.0))
        .expect_err("set_index on an empty list must fail");
    assert!(
        empty_error.to_string().contains("out of bounds")
            && empty_error.to_string().contains("empty"),
        "empty-list set_index error should explain the empty boundary: {empty_error}"
    );

    let mut singleton = Value::list(vec![Value::Number(1.0)]);
    for index in [1usize, 999usize] {
        let error = singleton
            .set_index(index, Value::Number(2.0))
            .expect_err("out-of-bounds set_index must fail");
        let text = error.to_string();
        assert!(
            text.contains("out of bounds") && text.contains("length is 1"),
            "out-of-bounds error for index {index} should report the length: {text}"
        );
    }

    let mut text = Value::Text("not a container");
    assert!(!text.set_field("field", Value::Number(1.0)));
    assert!(!text.append(Value::Number(1.0)));
    let other = Value::Text("ok");
    assert!(!Value::Number(1.0).append_text("x"));
    assert!(
        !text.try_concat_text(&Value::Number(1.0)),
        "try_concat_text must reject a non-text right operand"
    );
    assert!(
        !Value::Number(1.0).try_concat_text(&other),
        "try_concat_text must reject a non-text receiver"
    );
    assert!(!Value::YesNo(true).append(Value::Nothing()));

    let map_error = Value::record(Fields::new())
        .into_mapped(|_| Ok(Value::Nothing()))
        .expect_err("map on a non-list must fail");
    assert!(
        map_error.to_string().contains("map requires a list"),
        "non-list map error should name the requirement: {map_error}"
    );

    let filter_error = Value::Text("not a list")
        .into_filtered(|_| Ok(true))
        .expect_err("filter on a non-list must fail");
    assert!(
        filter_error.to_string().contains("filter requires a list"),
        "non-list filter error should name the requirement: {filter_error}"
    );

    let at_span = Span::new(7, 3);
    let mapped_bit = Value::Number(1.0)
        .into_mapped_at(at_span, |_| Ok(Value::Nothing()))
        .expect_err("map on a non-list must fail");
    assert_eq!(
        mapped_bit.span().copied(),
        Some(at_span),
        "into_mapped_at must report the caller's span instead of an unknown location"
    );
    let filtered_bit = Value::YesNo(true)
        .into_filtered_at(at_span, |_| Ok(true))
        .expect_err("filter on a non-list must fail");
    assert_eq!(
        filtered_bit.span().copied(),
        Some(at_span),
        "into_filtered_at must report the caller's span instead of an unknown location"
    );

    let mut record = Value::record(Fields::new());
    assert!(record.set_field("ok", Value::Number(1.0)));
    assert!(!record.append(Value::Number(2.0)));
    assert!(!record.append_text("no"));
}

#[test]
fn edge_perceus_unique_operations_perform_zero_extra_allocations() {
    let _guard = serial();
    warm_cycle_registry_and_mutation_log();

    // List append: the first append after capacity is exhausted may grow the
    // buffer; subsequent appends inside spare capacity must allocate nothing.
    let mut list = Value::list(vec![
        Value::YesNo(true),
        Value::YesNo(false),
        Value::YesNo(true),
        Value::YesNo(false),
    ]);
    let list_id = list.heap_identity().expect("list has a node");
    assert!(list.append(Value::YesNo(true)));
    let (result, allocs) = measure_allocations(|| list.append(Value::YesNo(false)));
    assert!(result);
    assert_eq!(
        allocs, 0,
        "unique list append with spare capacity must allocate no extra memory"
    );
    assert_eq!(list.heap_identity(), Some(list_id));

    // List set_index on a uniquely owned heap-backed list writes in place.
    let (result, allocs) = measure_allocations(|| list.set_index(1, Value::YesNo(true)));
    assert!(result.is_ok());
    assert_eq!(
        allocs, 0,
        "unique list set_index must allocate no extra memory"
    );
    assert_eq!(list.heap_identity(), Some(list_id));

    // List map/filter: warm the node's cycle registration once, then measure a
    // consuming transform that keeps the same node and buffer.
    let (mapped, _) = measure_allocations(|| {
        Value::list(vec![
            Value::YesNo(true),
            Value::YesNo(false),
            Value::YesNo(true),
            Value::YesNo(false),
        ])
        .into_mapped(|value| match value.kind() {
            ValueKind::YesNo(flag) => Ok(Value::YesNo(!flag)),
            other => panic!("expected yes/no, got {other:?}"),
        })
    });
    let mapped = mapped.expect("unique map succeeds");
    let mapped_id = mapped.heap_identity().expect("map keeps a list node");
    let (mapped_again, allocs) = measure_allocations(|| {
        mapped
            .into_mapped(|value| match value.kind() {
                ValueKind::YesNo(flag) => Ok(Value::YesNo(!flag)),
                other => panic!("expected yes/no, got {other:?}"),
            })
            .expect("unique map succeeds")
    });
    assert_eq!(
        allocs, 0,
        "warm unique list map must allocate no extra memory"
    );
    assert_eq!(mapped_again.heap_identity(), Some(mapped_id));

    let (filtered, allocs) = measure_allocations(|| {
        mapped_again
            .into_filtered(|value| match value.kind() {
                ValueKind::YesNo(flag) => Ok(flag),
                other => panic!("expected yes/no, got {other:?}"),
            })
            .expect("unique filter succeeds")
    });
    assert_eq!(
        allocs, 0,
        "warm unique list filter must allocate no extra memory"
    );
    assert_eq!(filtered.heap_identity(), Some(mapped_id));

    // Record update of an existing field reuses its map without a String key
    // allocation or a fresh field map.
    let mut record = Value::record(Fields::from([("count".to_string(), Value::Number(1.0))]));
    let record_id = record.heap_identity().expect("record has a node");
    assert!(record.set_field("count", Value::Number(2.0)));
    let (updated, allocs) = measure_allocations(|| record.set_field("count", Value::Number(3.0)));
    assert!(updated);
    assert_eq!(
        allocs, 0,
        "unique record field update must allocate no extra memory"
    );
    assert_eq!(record.heap_identity(), Some(record_id));
    assert_eq!(number_of(record_field(&record, "count")), 3.0);

    // Object update takes the same unique field-map path.
    let mut object = Value::object(
        "Counter".to_string(),
        Fields::from([("count".to_string(), Value::Number(1.0))]),
    );
    let object_id = object.heap_identity().expect("object has a node");
    assert!(object.set_field("count", Value::Number(2.0)));
    let (updated, allocs) = measure_allocations(|| object.set_field("count", Value::Number(3.0)));
    assert!(updated);
    assert_eq!(
        allocs, 0,
        "unique object field update must allocate no extra memory"
    );
    assert_eq!(object.heap_identity(), Some(object_id));
    assert_eq!(number_of(object_field(&object, "count")), 3.0);

    // Text concat reuses a warm heap buffer and keeps inline short strings
    // inline without allocating.
    let mut long_text = Value::Text(format!(
        "a long text value with spare capacity {}",
        "0123456789".repeat(4)
    ));
    let long_id = long_text
        .heap_identity()
        .expect("long text has a heap node");
    assert!(long_text.append_text("m"));
    let (appended, allocs) = measure_allocations(|| long_text.append_text("n"));
    assert!(appended);
    assert_eq!(
        allocs, 0,
        "unique text append inside spare capacity must allocate no extra memory"
    );
    assert_eq!(long_text.heap_identity(), Some(long_id));

    let right = Value::Text("right");
    let (concatenated, allocs) = measure_allocations(|| long_text.try_concat_text(&right));
    assert!(concatenated);
    assert_eq!(
        allocs, 0,
        "unique try_concat_text inside spare capacity must allocate no extra memory"
    );
    assert_eq!(long_text.heap_identity(), Some(long_id));

    let mut inline = Value::Text("ab");
    let inline_id = inline
        .heap_identity()
        .expect("short text still has a Value node");
    let (appended, allocs) = measure_allocations(|| inline.append_text("cd"));
    assert!(appended);
    assert_eq!(
        allocs, 0,
        "inline text append that stays inline must allocate no extra memory"
    );
    assert_eq!(inline.heap_identity(), Some(inline_id));

    // Positive control: the tracking allocator must observe a real allocation
    // on the same armed path.
    let (control, control_allocs) = measure_allocations(|| {
        Value::list(vec![
            Value::YesNo(true),
            Value::YesNo(false),
            Value::YesNo(true),
        ])
    });
    assert_eq!(list_items(&control).len(), 3);
    assert!(
        control_allocs > 0,
        "constructing a heap-backed list must visibly allocate on the armed tracking path"
    );
}

#[test]
fn edge_shared_header_promotion_and_weak_reuse_semantics() {
    let _guard = serial();
    let shared = Shared::new_typed(vec![1_u32, 2, 3], TYPE_LIST);
    let before_shared = shared_rc_atomic_operations();
    let before_promotions = rc_promotion_operations();
    reset_local_rc_fast_path_operations();

    let clone = shared.clone();
    assert!(Shared::ptr_eq(&shared, &clone));
    assert_eq!(shared.strong_count(), 2);
    drop(clone);
    assert_eq!(shared.strong_count(), 1);
    assert_eq!(
        shared_rc_atomic_operations(),
        before_shared,
        "local Shared clone/drop must not use shared atomic operations"
    );
    assert_eq!(
        rc_promotion_operations(),
        before_promotions,
        "local Shared use must not promote"
    );
    assert!(local_rc_fast_path_operations() > 0);

    let mut unique = shared;
    let mutable = Shared::get_mut(&mut unique).expect("unique handle allows mutable access");
    mutable[0] = 4;
    assert_eq!(*unique, vec![4, 2, 3]);

    let weak = Shared::downgrade(&unique);
    let mut copy = unique.clone();
    Shared::make_mut(&mut unique).push(5);
    assert_eq!(
        *unique,
        vec![4, 2, 3, 5],
        "an external weak handle must force a copy before mutation"
    );
    assert_eq!(
        *copy,
        vec![4, 2, 3],
        "the other strong handle keeps its own copy"
    );
    assert!(
        Shared::try_get_mut(&mut copy).is_err(),
        "a shared handle must report SharedBorrowError from try_get_mut"
    );

    // Promote explicitly, then verify upgrade uses shared atomic operations.
    copy.promote();
    assert!(
        rc_promotion_operations() > before_promotions,
        "explicit promote must record a promotion"
    );
    let atomic_before = shared_rc_atomic_operations();
    let upgraded = weak.upgrade().expect("live allocation upgrades");
    assert_eq!(Shared::as_ptr(&upgraded), Shared::as_ptr(&copy));
    drop(upgraded);
    assert!(
        shared_rc_atomic_operations() > atomic_before,
        "weak upgrade/drop after promotion must use shared atomic operations"
    );

    unique.promote();
    let transferred = unique.clone();
    let handle = std::thread::spawn(move || {
        assert_eq!(transferred.len(), 4);
        assert_eq!(transferred[3], 5);
    });
    assert!(handle.join().is_ok());

    drop(copy);
    drop(unique);
    assert!(
        weak.upgrade().is_none(),
        "the weak handle must observe strong count zero after the last owner drops"
    );
    drop(weak);
}

#[test]
fn edge_language_map_and_filter_reuse_consuming_transform_on_both_engines() {
    let _guard = serial();
    let sources = [
        (
            "flat map preserves the source binding and returns the mapped list",
            "to double(x)\n    give back x * 2\nend\nset xs to [1, 2, 3, 4]\nset ys to map(xs, double)\nexpect xs to be [1, 2, 3, 4]\nexpect ys to be [2, 4, 6, 8]\n",
        ),
        (
            "list.map over a temporary receiver uses the consuming transform",
            "to double(x)\n    give back x * 2\nend\nexpect list.map([1, 2, 3], double) to be [2, 4, 6]\n",
        ),
        (
            "list.map over a named receiver keeps that binding unchanged",
            "to double(x)\n    give back x * 2\nend\nset xs to [1, 2, 3]\nset ys to list.map(xs, double)\nexpect xs to be [1, 2, 3]\nexpect ys to be [2, 4, 6]\n",
        ),
        (
            "literal method map over a temporary receiver",
            "to double(x)\n    give back x * 2\nend\nexpect [1, 2, 3].map(double) to be [2, 4, 6]\n",
        ),
        (
            "variable method map preserves the receiver",
            "to double(x)\n    give back x * 2\nend\nset xs to [1, 2, 3]\nset ys to xs.map(double)\nexpect xs to be [1, 2, 3]\nexpect ys to be [2, 4, 6]\n",
        ),
        (
            "flat filter preserves the source binding and returns the kept items",
            "to above_two(x)\n    give back x > 2\nend\nset xs to [1, 2, 3, 4]\nset ys to filter(xs, above_two)\nexpect xs to be [1, 2, 3, 4]\nexpect ys to be [3, 4]\n",
        ),
        (
            "list.filter over a temporary receiver compacts in place",
            "to odd(x)\n    give back x mod 2 is 1\nend\nexpect list.filter([1, 2, 3, 4, 5], odd) to be [1, 3, 5]\n",
        ),
        (
            "list.filter over a named receiver preserves it and handles empty results",
            "to never(x)\n    give back x > 10\nend\nset xs to [1, 2, 3]\nset ys to list.filter(xs, never)\nexpect xs to be [1, 2, 3]\nexpect ys to be []\n",
        ),
        (
            "filter after map leaves both intermediate and source bindings intact",
            "to double(x)\n    give back x * 2\nend\nto big(x)\n    give back x > 4\nend\nset xs to [1, 2, 3]\nset mapped to map(xs, double)\nset kept to filter(mapped, big)\nexpect xs to be [1, 2, 3]\nexpect mapped to be [2, 4, 6]\nexpect kept to be [6]\n",
        ),
    ];
    for engine in ["walker", "bytecode"] {
        for (label, source) in sources {
            let outcome = run_engine(source, engine).map_err(|error| error.to_string());
            assert_eq!(
                outcome,
                Ok(()),
                "{engine} failed {label}: expectations in the fixture must hold"
            );
        }
    }
}

#[test]
fn edge_explicit_collection_unions_buffered_roots_for_deep_chain() {
    let _guard = serial();
    collect_cycles();

    let depth = 512;
    let mut root = Value::record(Fields::new());
    let watch = match root.kind() {
        ValueKind::Record(fields) => Shared::downgrade(&fields),
        other => panic!("expected a record, got {other:?}"),
    };
    let mut parent_addresses = Vec::with_capacity(depth);
    for step in 0..depth {
        let mut parent = Value::record(Fields::new());
        assert!(
            parent.set_field("next", root),
            "unique parent field write {step} must succeed"
        );
        parent_addresses.push(purple_root_address(&parent).expect("heap value"));
        root = parent;
    }
    let buffered = buffered_purple_addresses();
    assert!(
        parent_addresses
            .iter()
            .all(|address| buffered.contains(address)),
        "each unique field write must buffer its parent root"
    );

    collect_cycles();
    let buffered = buffered_purple_addresses();
    assert!(
        parent_addresses
            .iter()
            .all(|address| !buffered.contains(address)),
        "union snapshot collection must drain every buffered root"
    );
    assert!(
        watch.upgrade().is_some(),
        "a chain reachable from a live binding must survive collection"
    );

    drop(root);
    collect_cycles();
    assert!(
        watch.upgrade().is_none(),
        "the released chain's storage must be reclaimed cleanly"
    );
}

#[test]
fn edge_shared_alias_in_deep_chain_survives_until_the_alias_drops() {
    let _guard = serial();
    collect_cycles();

    let mut root = Value::record(Fields::new());
    let watch = match root.kind() {
        ValueKind::Record(fields) => Shared::downgrade(&fields),
        other => panic!("expected a record, got {other:?}"),
    };
    let kept = root.clone();
    for _ in 0..256 {
        let mut parent = Value::record(Fields::new());
        assert!(parent.set_field("next", root));
        root = parent;
    }

    collect_cycles();
    assert!(
        watch.upgrade().is_some(),
        "the live alias must keep the chain reachable through collection"
    );
    drop(root);
    collect_cycles();
    assert!(
        watch.upgrade().is_some(),
        "the chain must survive while the outside alias remains bound"
    );
    drop(kept);
    let (sentinel, sentinel_address) = shared_live_sentinel();
    assert!(
        buffered_purple_addresses().contains(&sentinel_address),
        "the sentinel must be buffered in the shared handoff queue"
    );
    collect_cycles();
    assert!(
        !buffered_purple_addresses().contains(&sentinel_address),
        "collection must drain the shared handoff queue"
    );
    assert_eq!(
        thread_purple_roots_buffered(),
        0,
        "collection must drain this thread's private purple buffer"
    );
    assert!(
        watch.upgrade().is_none(),
        "dropping the last outside alias must let collection reclaim the chain"
    );
    drop(sentinel);
}

#[test]
fn failure_reuse_shared_borrow_and_bounds_return_clean_errors() {
    let _guard = serial();

    let shared = Shared::new_typed(vec![1_u32, 2], TYPE_LIST);
    let mut alias = shared.clone();
    assert!(
        Shared::try_get_mut(&mut alias).is_err(),
        "a shared handle must reject an exclusive borrow with SharedBorrowError"
    );

    let mut record = Value::record(Fields::new());
    assert!(
        record.set_index(0, Value::Number(1.0)).is_err(),
        "set_index on a non-list must return Error::Runtime"
    );
    assert!(
        Value::Number(1.0).into_filtered(|_| Ok(true)).is_err(),
        "filter on a non-list must return Error::Runtime"
    );
}
