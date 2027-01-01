//! Phase 158 — bounded Bacon-Rajan purple-root buffering for cycle collection.
//!
//! The collector used to snapshot every registered cycle node on every pass, so
//! one pass cost O(live heap) and a long-running program paid a full-heap pause
//! at every cadence tick. Collection is now driven by a bounded buffer of purple
//! roots — nodes a cycle-closing write published, or whose reference count
//! dropped — and one incremental step examines at most `PURPLE_SWEEP_BUDGET` of
//! them and visits at most `PURPLE_SWEEP_NODE_BUDGET` cycle nodes, carrying an
//! unfinished component sweep to the next step.
//!
//! Everything is observed through `SharedWeak<Fields>`, so a test can tell that
//! the storage was actually freed instead of merely becoming unreachable. No
//! test reads a wall clock, the network or the filesystem.

use std::sync::Arc;

use redblue::intrusive::SharedWeak;
use redblue::parser::Stmt;
use redblue::{
    buffered_purple_addresses, collect_cycles, collect_cycles_step, purple_root_address,
    thread_purple_roots_buffered, CapturedScope, Fields, FunctionBody, FunctionValue, Shared,
    Value, ValueKind, PURPLE_SWEEP_BUDGET, PURPLE_SWEEP_NODE_BUDGET,
};

/// Serialises the tests in this file with the library's process-wide cycle-test
/// guard.
///
/// The purple buffer and the cycle registry are process-wide, so a step run by
/// one test can consume a root another test is still building with the raw-map
/// `force_insert` escape hatch. On drop the library guard clears this thread's
/// private purple roots and seals its TLS teardown, so after the lock is
/// released the test thread cannot flush stale roots or publish a staged
/// registry slot while the next test runs; a live promoted registry entry
/// survives a mid-test lock handoff. The shared handoff path is exercised
/// explicitly by the library's own handoff and thread-teardown tests.
fn test_lock() -> redblue::CycleTestLock {
    redblue::cycle_test_lock()
}

/// Drains every root buffered before the measured window, so a test's counts are
/// its own and not another test's leftovers.
fn settle() {
    collect_cycles();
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

/// The fields storage behind a record value.
fn fields_of(value: &Value) -> Shared<Fields> {
    match value.kind() {
        ValueKind::Record(fields) => fields,
        other => panic!("expected a record, got {other:?}"),
    }
}

/// A function value that closes over one scope.
fn closure_capturing(name: &str, captured: CapturedScope) -> Value {
    let body = Arc::new(Vec::<Stmt>::new());
    let scopes = Arc::new(vec![captured]);
    Value::Function(Box::new(FunctionValue::new(
        name.to_string(),
        Vec::new(),
        FunctionBody::Statements(body),
        scopes,
    )))
}

/// Writes a field through the map a record already owns.
///
/// The language surface copies before writing, so it cannot build a
/// self-capturing cycle. This is the escape hatch that closes the cycle on the
/// node a captured clone still points at; it registers the node it wrote
/// through, exactly as a runtime write does.
fn force_insert(value: &Value, name: &str, item: Value) {
    let fields = Shared::as_ptr(&fields_of(value)) as *mut Fields;
    // SAFETY: the test is the only thread touching the record, and the map is
    // not borrowed across the call.
    unsafe {
        (*fields).insert(name.to_string(), item);
    }
    value.register_cycle_candidate();
}

/// Removes a field through the map a record already owns, so a test can free a
/// cycle's storage before a sweep runs.
fn force_remove(value: &Value, name: &str) {
    let fields = Shared::as_ptr(&fields_of(value)) as *mut Fields;
    // SAFETY: the same single-threaded, unborrowed-map argument as
    // [`force_insert`].
    unsafe {
        (*fields).shift_remove(name);
    }
}

/// A record whose `self` field holds a closure that captures the record again,
/// plus the weak handle that observes whether its field storage was freed.
fn self_cycle() -> (Value, SharedWeak<Fields>) {
    let record = Value::record(Fields::new());
    let watch = Shared::downgrade(&fields_of(&record));

    let mut captured = CapturedScope::new();
    captured.insert("record".to_string(), record.clone());
    let closure = closure_capturing("self_cycle", captured);
    force_insert(&record, "self", closure);

    (record, watch)
}

/// A chain `root -> child -> ... -> bottom` whose bottom closes back to `root`,
/// giving a genuine cycle the sweep has to break.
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

#[test]
fn edge_purple_sweep_is_bounded_per_step() {
    let _serial = test_lock();
    settle();
    assert_eq!(
        thread_purple_roots_buffered(),
        0,
        "the measured window must start with an empty private purple buffer"
    );

    // More independent self-cycles than one bounded step can examine, even if a
    // cycle contributes a single purple root, so the step must leave work behind.
    let cycles = PURPLE_SWEEP_BUDGET + 22;
    let mut watches = Vec::with_capacity(cycles);
    let mut addresses = Vec::with_capacity(cycles);
    for _ in 0..cycles {
        let (record, watch) = self_cycle();
        addresses.push(purple_root_address(&record).expect("heap value"));
        watches.push(watch);
        drop(record);
    }
    // Capture the buffer snapshot the step will consume. Every test in this
    // binary holds the shared serial guard, so this window contains only roots
    // from this test; each created cycle's record address must appear in it.
    let measured_roots = buffered_purple_addresses();
    let own_buffered = addresses
        .iter()
        .filter(|address| measured_roots.contains(address))
        .count();
    assert!(
        own_buffered > PURPLE_SWEEP_BUDGET,
        "the test must buffer more roots than a single step can examine, buffered {own_buffered}"
    );

    let report = collect_cycles_step();

    assert!(
        report.examined > 0 && report.examined <= PURPLE_SWEEP_BUDGET,
        "one step must examine between one and its candidate budget of roots"
    );
    assert!(
        report.nodes_visited <= PURPLE_SWEEP_NODE_BUDGET,
        "one step must stay inside its node budget, visited {} nodes",
        report.nodes_visited
    );
    let buffered_after = buffered_purple_addresses();
    assert!(
        buffered_after
            .iter()
            .all(|address| measured_roots.contains(address)),
        "the step must not introduce roots from outside this test's measured window"
    );
    let own_after = measured_roots
        .iter()
        .filter(|address| buffered_after.contains(address))
        .count();
    assert_eq!(
        report.deferred, own_after,
        "the deferred count must exactly match this test's roots left buffered"
    );
    assert_eq!(
        report.examined + report.skipped_dead + report.deferred,
        measured_roots.len(),
        "every buffered root must be examined, skipped as dead, or deferred exactly once"
    );
    assert!(
        report.deferred > 0,
        "the roots the step did not examine must stay buffered for the next step"
    );

    let reclaimed = watches
        .iter()
        .filter(|watch| watch.upgrade().is_none())
        .count();
    assert!(
        reclaimed > 0,
        "the step must reclaim at least one cycle whose root it examined"
    );
    assert!(
        reclaimed < cycles,
        "a bounded step must leave some deferred cycles unreclaimed"
    );

    // Put a live sentinel in the shared handoff queue so its stable address
    // proves the drain consumed the queue without consulting freed addresses.
    let (sentinel, sentinel_address) = shared_live_sentinel();
    assert!(
        buffered_purple_addresses().contains(&sentinel_address),
        "the sentinel worker must flush its root to the shared handoff queue"
    );
    collect_cycles();
    assert!(
        watches.iter().all(|watch| watch.upgrade().is_none()),
        "draining the buffer must reclaim every buffered cycle"
    );
    assert!(
        !buffered_purple_addresses().contains(&sentinel_address),
        "a drained buffer must hold no roots"
    );
    drop(sentinel);
}

#[test]
fn edge_thousand_node_cycle_is_reclaimed_by_a_bounded_sweep() {
    let _serial = test_lock();
    settle();

    let depth = 1_000;
    let (root, watch) = deep_cycle(depth);
    drop(root);
    assert!(
        watch.upgrade().is_some(),
        "the closing edge must make the chain a real cycle, not a freeable chain"
    );

    let report = collect_cycles_step();

    assert!(report.examined > 0, "the buffered root must be examined");
    assert!(
        report.nodes_visited <= PURPLE_SWEEP_NODE_BUDGET,
        "one step must visit at most its node budget even for a {depth}-node cycle, visited {}",
        report.nodes_visited
    );
    assert!(
        report.sweep_pending,
        "a {depth}-node cycle cannot be trial-deleted inside one bounded step"
    );
    assert!(
        watch.upgrade().is_some(),
        "a step that spent its node budget must leave the {depth}-node cycle alive for the next step"
    );

    // Every following step resumes the carried component sweep and stays inside
    // the same node budget; together they finish the trial deletion.
    let mut steps = 1;
    loop {
        let report = collect_cycles_step();
        assert!(
            report.nodes_visited <= PURPLE_SWEEP_NODE_BUDGET,
            "every resumed step must stay inside the node budget, visited {}",
            report.nodes_visited
        );
        steps += 1;
        if !report.sweep_pending {
            break;
        }
        assert!(
            steps < 64,
            "a {depth}-node cycle must finish in a bounded number of steps"
        );
    }
    assert!(
        steps > 1,
        "a {depth}-node cycle must need more than one bounded step"
    );
    assert!(
        watch.upgrade().is_none(),
        "the carried component sweep must reclaim the {depth}-node cycle once its steps finish"
    );

    collect_cycles();
    assert!(
        watch.upgrade().is_none(),
        "the reclaimed cycle's storage must stay gone"
    );
}

#[test]
fn edge_live_cycle_reachable_from_a_root_survives_bounded_sweeps() {
    let _serial = test_lock();
    settle();
    assert_eq!(
        thread_purple_roots_buffered(),
        0,
        "the measured window must start with an empty private purple buffer"
    );

    let (record, watch) = self_cycle();
    let address = purple_root_address(&record).expect("heap value");
    // Every test in this binary holds the shared serial guard, so this snapshot
    // is the measured window the bounded steps consume.
    let measured_roots = buffered_purple_addresses();
    assert!(
        measured_roots.contains(&address),
        "the live cycle's root must be buffered for the bounded sweeps"
    );

    for _ in 0..4 {
        let buffered_before = buffered_purple_addresses();
        assert!(
            buffered_before
                .iter()
                .all(|buffered| measured_roots.contains(buffered)),
            "no root outside this test's measured window may enter the buffer"
        );
        let window_before = measured_roots
            .iter()
            .filter(|root| buffered_before.contains(root))
            .count();
        let report = collect_cycles_step();
        let buffered_after = buffered_purple_addresses();
        assert!(
            buffered_after
                .iter()
                .all(|buffered| measured_roots.contains(buffered)),
            "a step must not introduce roots outside this test's measured window"
        );
        let window_after = measured_roots
            .iter()
            .filter(|root| buffered_after.contains(root))
            .count();
        assert!(
            report.examined <= PURPLE_SWEEP_BUDGET,
            "a step cannot examine more roots than its candidate budget"
        );
        assert_eq!(
            report.deferred, window_after,
            "the deferred count must exactly match this test's roots left buffered"
        );
        assert_eq!(
            report.examined + report.skipped_dead + report.deferred,
            window_before,
            "every buffered root must be examined, skipped as dead, or deferred exactly once"
        );
        assert!(
            watch.upgrade().is_some(),
            "the live cycle must survive each bounded sweep step"
        );
    }
    collect_cycles();

    let fields = watch
        .upgrade()
        .expect("a cycle still reachable from a live binding must never be freed");
    assert!(
        fields.contains_key("self"),
        "the surviving cycle must keep its closing edge"
    );
    drop(fields);

    // The release re-buffers the record, so the next drain reclaims it.
    drop(record);
    collect_cycles();
    assert!(
        watch.upgrade().is_none(),
        "once the last outside root drops, the buffered cycle must be reclaimed"
    );
}

#[test]
fn edge_sweep_recovers_from_a_dead_purple_root() {
    let _serial = test_lock();
    settle();

    // Garbage that is still a live cycle when the step runs.
    let (garbage, garbage_watch) = self_cycle();
    drop(garbage);

    // A second cycle whose storage is released before the step, so its buffered
    // purple roots can no longer be upgraded.
    let (dead, dead_watch) = self_cycle();
    force_remove(&dead, "self");
    drop(dead);
    assert!(
        dead_watch.upgrade().is_none(),
        "the dead cycle must be freed by plain reference counting first"
    );

    let report = collect_cycles_step();

    assert!(
        report.skipped_dead >= 1,
        "a buffered root whose storage is gone must be reported as skipped, not abort the step"
    );
    assert!(
        report.examined >= 1,
        "the step must still examine the roots that are alive"
    );
    assert!(
        garbage_watch.upgrade().is_none(),
        "a dead root earlier in the batch must not stop the sweep reclaiming later garbage"
    );

    collect_cycles();
}

#[test]
fn edge_an_empty_purple_buffer_makes_a_step_a_noop() {
    let _serial = test_lock();
    settle();

    let report = collect_cycles_step();

    assert_eq!(report.examined, 0, "an empty buffer has nothing to examine");
    assert_eq!(report.skipped_dead, 0, "an empty buffer skips nothing");
    assert_eq!(report.deferred, 0, "an empty buffer defers nothing");
    assert_eq!(
        thread_purple_roots_buffered(),
        0,
        "a no-op step must not leave roots in this thread's buffer"
    );
}
