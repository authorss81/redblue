//! Phase 343 — MEM-001 Layer 3: per-thread trial-deletion collection,
//! first-class `Weak` references, deterministic scope cleanup and leak
//! verification.
//!
//! The tests drive both the tree-walker and the bytecode VM through real
//! programs, and use the host `Value` model for graph shapes the language
//! surface intentionally copies away. Every leak-window test is serialized
//! because the Layer 1 exit verifier observes process-wide live `CycleCell`
//! nodes.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use redblue::intrusive::SharedWeak;
use redblue::parser::Stmt;
use redblue::{
    collect_cycles, purple_roots_buffered, run_isolated_in, Error, Fields, FunctionBody,
    FunctionValue, LeakVerification, Shared, Value, ValueKind,
};

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Runs `source` on the named engine and returns its captured stdout together
/// with the outcome.
fn run_source(source: &str, engine: &str) -> Result<String, Error> {
    let tokens = redblue::lexer::Lexer::tokenize(source)?;
    let ast = redblue::parser::parse(tokens)?;
    let root = Path::new(".");
    match engine {
        "walker" => {
            let (mut vm, result) = run_isolated_in(&ast, root);
            let output = vm.take_output().join("\n");
            drop(vm);
            result?;
            Ok(output)
        }
        "bytecode" => {
            let chunk = redblue::bytecode::compile_program(&ast)?;
            let mut vm = redblue::bytecode::vm::BytecodeVm::new_in(root);
            vm.set_echo(false);
            let outcome = vm.run(&chunk);
            let output = vm.take_output().join("\n");
            drop(vm);
            outcome?;
            Ok(output)
        }
        other => panic!("unknown engine {other}"),
    }
}

/// The fields storage behind a record value.
fn fields_of(value: &Value) -> Shared<Fields> {
    match value.kind() {
        ValueKind::Record(fields) => fields,
        other => panic!("expected a record, got {other:?}"),
    }
}

/// The fields storage behind an object value.
fn object_fields_of(value: &Value) -> Shared<Fields> {
    match value.kind() {
        ValueKind::Object(object) => object.fields,
        other => panic!("expected an object, got {other:?}"),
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

/// Writes a record field through the map the node itself owns, bypassing the
/// copy-on-write surface so a real host-side cycle can be constructed.
fn force_insert(value: &Value, name: &str, item: Value) {
    let fields = Shared::as_ptr(&fields_of(value)) as *mut Fields;
    // SAFETY: the tests are serialized and no map borrow is held across this
    // insertion; the raw write keeps the inserted edge on the same node.
    unsafe {
        (*fields).insert(name.to_string(), item);
    }
    value.register_cycle_candidate();
}

/// The object counterpart of [`force_insert`].
fn force_insert_object(value: &Value, name: &str, item: Value) {
    let fields = Shared::as_ptr(&object_fields_of(value)) as *mut Fields;
    // SAFETY: the same single-threaded, unborrowed-map argument as
    // [`force_insert`].
    unsafe {
        (*fields).insert(name.to_string(), item);
    }
    value.register_cycle_candidate();
}

/// Builds a self-cycle whose edge goes through a captured closure.
fn closure_record_cycle() -> (Value, SharedWeak<Fields>) {
    let record = Value::record(Fields::new());
    let watch = Shared::downgrade(&fields_of(&record));
    let mut captured = indexmap::IndexMap::new();
    captured.insert("record".to_string(), record.clone());
    let closure = closure_capturing("self_capture", captured);
    force_insert(&record, "self", closure);
    (record, watch)
}

#[test]
fn edge_weak_upgrade_and_is_alive_work_on_both_engines() {
    let _guard = serial();
    let source = r#"
set live to {name: "x", items: [1, 2, 3]}
set w to weak(live)
say is_alive(w)
set u to upgrade(w)
say u.name
say u.items[2]
say type_of(w)
say w is w

to make_weak(r)
    give back weak(r)
end
set dead to make_weak({name: "gone"})
say is_alive(dead)
say type_of(upgrade(dead))
"#;

    for engine in ["walker", "bytecode"] {
        let output = run_source(source, engine)
            .unwrap_or_else(|error| panic!("{engine} weak program failed: {error}"));
        assert_eq!(
            output, "yes\nx\n3\nweak\nyes\nno\nnothing",
            "{engine} produced the wrong weak output"
        );
    }
    collect_cycles();
}

#[test]
fn failure_weak_builtins_reject_wrong_arity_and_type() {
    let _guard = serial();
    for engine in ["walker", "bytecode"] {
        for (source, needle) in [
            ("weak()", "weak"),
            ("weak(1, 2)", "weak"),
            ("weak(1)", "weak"),
            ("weak(nothing)", "weak"),
            ("weak(yes)", "weak"),
            ("upgrade()", "upgrade"),
            ("upgrade(1, 2)", "upgrade"),
            ("is_alive()", "is_alive"),
            ("is_alive(1, 2)", "is_alive"),
            ("upgrade(1)", "weak"),
            ("upgrade(\"not a weak\")", "weak"),
            ("is_alive(\"not a weak\")", "weak"),
        ] {
            let error = run_source(source, engine)
                .expect_err("a malformed weak call must be a clean runtime error");
            assert!(
                error.to_string().contains(needle),
                "{engine} error for `{source}` should name `{needle}`: {error}"
            );
        }
    }
    collect_cycles();
}

#[test]
fn edge_weak_breaks_parent_child_cycles_and_cyclic_graphs_leak_zero() {
    let _guard = serial();
    collect_cycles();
    let verification = LeakVerification::start().expect("leak verifier window should open");

    // Parent -> child strong, child -> parent weak: dropping the parent must
    // reclaim the pair by construction without asking the trial-deletion
    // collector to walk a cycle.
    let parent = Value::record(Fields::new());
    let child = Value::record(Fields::new());
    let parent_weak = parent.downgrade().expect("record is heap-backed");
    let child_weak = child.downgrade().expect("record is heap-backed");
    assert!(parent_weak.ptr_eq(&parent_weak.clone()));
    assert!(parent_weak.is_alive() && child_weak.is_alive());
    force_insert(&parent, "child", child.clone());
    force_insert(&child, "parent", Value::Weak(parent_weak.clone()));
    drop(parent);
    assert!(
        !parent_weak.is_alive(),
        "a weak child->parent edge must not keep the parent alive"
    );
    assert!(
        parent_weak.upgrade().is_none(),
        "upgrading a dead weak reference must answer nothing"
    );
    drop(child);
    assert!(
        !child_weak.is_alive(),
        "dropping the only strong owner of the child must free it"
    );

    // Upgrading a live weak reference produces a real strong owner.
    let live = Value::record(Fields::from([("name".to_string(), Value::Text("kept"))]));
    let live_weak = live.downgrade().expect("record is heap-backed");
    let upgraded = live_weak.upgrade().expect("live weak must upgrade");
    drop(live);
    assert!(
        live_weak.is_alive(),
        "an upgraded strong handle must keep the target alive"
    );
    assert_eq!(
        match upgraded.kind() {
            ValueKind::Record(fields) => fields.get("name").cloned(),
            other => panic!("expected a record, got {other:?}"),
        }
        .and_then(|value| match value.kind() {
            ValueKind::Text(text) => Some(text.as_str().to_string()),
            _ => None,
        }),
        Some("kept".to_string())
    );
    drop(upgraded);
    assert!(
        !live_weak.is_alive(),
        "dropping the last upgraded strong handle must make the weak dead"
    );

    // Strong cycles through records, closures and objects still reclaim via
    // the per-thread trial-deletion collector.
    let record = Value::record(Fields::new());
    let record_watch = Shared::downgrade(&fields_of(&record));
    force_insert(&record, "self", record.clone());
    drop(record);

    let (closure_record, closure_watch) = closure_record_cycle();
    drop(closure_record);

    let object = Value::object("CycleNode".to_string(), Fields::new());
    let object_watch = Shared::downgrade(&object_fields_of(&object));
    force_insert_object(&object, "self", object.clone());
    drop(object);

    collect_cycles();
    assert!(
        record_watch.upgrade().is_none(),
        "record self-cycle must be reclaimed"
    );
    assert!(
        closure_watch.upgrade().is_none(),
        "closure/record cycle must be reclaimed"
    );
    assert!(
        object_watch.upgrade().is_none(),
        "object self-cycle must be reclaimed"
    );

    drop(parent_weak);
    drop(child_weak);
    collect_cycles();
    let report = verification
        .finish()
        .unwrap_or_else(|report| panic!("layer-3 cyclic cleanup leaked: {}", report.summary()));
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
fn edge_using_closes_lifo_early_return_loop_break_and_error_with_zero_leaks() {
    let _guard = serial();
    collect_cycles();

    let source = r#"
set outer to {close: to () say "outer" end}
set inner to {close: to () say "inner" end}
using outer as a then
    using inner as b then
        say "body"
    end
    say "middle"
end

to early()
    set resource to {close: to () say "return-close" end}
    using resource as r then
        say "return-body"
        give back 7
        say "unreachable"
    end
    say "after"
    give back 0
end
say early()

for each n in [1, 2, 3]
    using {close: to () say "loop-close" end} as r then
        say n
        if n is 2 then
            break
        end
    end
end

try
    using {close: to () say "error-close" end} as r then
        say "before-error"
        say 1 / 0
    end
catch error
    say "caught"
end
"#;
    let expected =
        "body\ninner\nmiddle\nouter\nreturn-body\nreturn-close\n7\n1\nloop-close\n2\nloop-close\nbefore-error\nerror-close\ncaught";

    for engine in ["walker", "bytecode"] {
        let verification = LeakVerification::start().expect("leak verifier window should open");
        let output = run_source(source, engine)
            .unwrap_or_else(|error| panic!("{engine} using program failed: {error}"));
        assert_eq!(output, expected, "{engine} cleanup order/set is wrong");
        drop(output);
        collect_cycles();
        let report = verification.finish().unwrap_or_else(|report| {
            panic!(
                "{engine} using/cleanup program leaked: {}",
                report.summary()
            )
        });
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
}

#[test]
fn edge_cross_thread_channel_weak_transfer_and_cycle_handoff_leak_zero() {
    let _guard = serial();
    collect_cycles();

    let source = r#"
set inputs to new channel
set jobs to new channel
set acks to new channel
set results to new channel

to producer()
    set payload to receive from inputs
    send weak(payload) to jobs
    receive from acks
    give back "produced"
end

to consumer()
    set w to receive from jobs
    set target to upgrade(w)
    send {name: target.name, last: target.scores[4], alive: is_alive(w)} to results
    send "ack" to acks
    give back "consumed"
end

send {name: "worker", scores: [1, 2, 3, 4, 5]} to inputs
set outcomes to parallel.run([producer, consumer])
set received to receive from results
say outcomes[0] + "/" + outcomes[1]
say received.name
say received.last
say received.alive
"#;

    for engine in ["walker", "bytecode"] {
        let verification = LeakVerification::start().expect("leak verifier window should open");
        let output = run_source(source, engine)
            .unwrap_or_else(|error| panic!("{engine} cross-thread weak program failed: {error}"));
        assert_eq!(
            output, "produced/consumed\nworker\n5\nyes",
            "{engine} cross-thread weak transfer returned the wrong output"
        );
        drop(output);
        collect_cycles();
        let report = verification.finish().unwrap_or_else(|report| {
            panic!(
                "{engine} cross-thread weak/channel program leaked: {}",
                report.summary()
            )
        });
        assert_eq!(report.net_live_nodes, 0, "{}", report.summary());
        assert_eq!(
            report.net_detached_registry_slots,
            0,
            "{}",
            report.summary()
        );
        assert!(report.is_clean(), "{}", report.summary());
    }

    // Host handoff: a promoted self-cycle crosses to a worker thread and is
    // dropped there; the weak handle returned to this thread must go dead once
    // collection reclaims the cycle, with the detached slot pruned cleanly.
    let verification = LeakVerification::start().expect("leak verifier window should open");
    let cycle = Value::record(Fields::new());
    force_insert(&cycle, "self", cycle.clone());
    let weak = cycle.downgrade().expect("cycle node is heap-backed");
    cycle.promote_for_send();
    let weak = std::thread::spawn(move || {
        assert!(weak.is_alive());
        drop(cycle);
        weak
    })
    .join()
    .expect("cycle handoff thread should finish");
    assert!(
        weak.is_alive(),
        "a self-cycle must stay alive until trial deletion breaks it"
    );
    collect_cycles();
    assert!(
        !weak.is_alive(),
        "the collector must reclaim the cross-thread cycle"
    );
    drop(weak);
    collect_cycles();
    let report = verification
        .finish()
        .unwrap_or_else(|report| panic!("host cross-thread cycle leaked: {}", report.summary()));
    assert_eq!(report.net_live_nodes, 0, "{}", report.summary());
    assert_eq!(
        report.net_detached_registry_slots,
        0,
        "{}",
        report.summary()
    );
    assert!(report.is_clean(), "{}", report.summary());
}

#[test]
fn edge_purple_roots_stay_private_to_their_thread_until_collection() {
    let _guard = serial();
    collect_cycles();

    let mut record = Value::record(Fields::new());
    assert!(record.set_field("turn", Value::Number(1.0)));
    assert!(
        purple_roots_buffered() >= 1,
        "a mutation on this thread must buffer a purple root"
    );
    let worker_visible = std::thread::spawn(purple_roots_buffered)
        .join()
        .expect("probe thread should finish");
    assert_eq!(
        worker_visible, 0,
        "a fresh thread must not observe another thread's private purple roots"
    );

    drop(record);
    collect_cycles();
    assert_eq!(
        purple_roots_buffered(),
        0,
        "explicit collection must drain the private purple buffer"
    );
}

#[test]
fn edge_weak_empty_nested_text_and_identity_boundaries() {
    let _guard = serial();
    let source = r#"
set empty to []
set empty_weak to weak(empty)
say is_alive(empty_weak)
say empty_weak is empty_weak
set empty_up to upgrade(empty_weak)
say length of empty_up
set holder to {text: "héllo ☃", nested: {levels: [[1], [2, 3]]}}
set text_weak to weak(holder.text)
say is_alive(text_weak)
say upgrade(text_weak) is "héllo ☃"
set nested_weak to weak(holder.nested)
set nested_back to upgrade(nested_weak)
say nested_back.levels[1][1]
"#;
    for engine in ["walker", "bytecode"] {
        let output = run_source(source, engine)
            .unwrap_or_else(|error| panic!("{engine} weak boundary program failed: {error}"));
        assert_eq!(
            output, "yes\nyes\n0\nyes\nyes\n3",
            "{engine} weak boundary output is wrong"
        );
    }

    let empty = Value::list(Vec::new());
    let weak = empty.downgrade().expect("empty list is heap-backed");
    let alias = weak.clone();
    assert!(weak.ptr_eq(&alias));
    assert!(alias.is_alive());
    drop(empty);
    assert!(
        !alias.is_alive(),
        "a weak alias must never keep an empty list alive"
    );
    assert!(alias.upgrade().is_none());
    collect_cycles();
}

#[test]
fn failure_nested_weak_calls_reject_misuse_on_both_engines() {
    let _guard = serial();
    for engine in ["walker", "bytecode"] {
        for (source, needle) in [
            (
                "set target to {a: 1}\nsay upgrade(is_alive(weak(target)))",
                "upgrade",
            ),
            (
                "set target to {a: 1}\nsay is_alive(upgrade(weak(target)))",
                "is_alive",
            ),
            ("set target to [1, 2]\nsay weak(target, target)", "weak"),
            ("say weak(1 + 2)", "weak"),
            ("say weak(no)", "weak"),
        ] {
            let error = run_source(source, engine)
                .expect_err("nested misuse of weak builtins must be a clean runtime error");
            assert!(
                error.to_string().contains(needle),
                "{engine} error for `{source}` should name `{needle}`: {error}"
            );
        }
    }
    collect_cycles();
}

#[test]
fn edge_parallel_threads_create_and_collect_cycles_without_global_registry() {
    let _guard = serial();
    collect_cycles();
    let verification = LeakVerification::start().expect("leak verifier window should open");

    let mut handles = Vec::new();
    for thread_index in 0..4 {
        handles.push(std::thread::spawn(move || {
            for round in 0..100 {
                let record = Value::record(Fields::new());
                let watch = Shared::downgrade(&fields_of(&record));
                force_insert(&record, "next", record.clone());
                assert!(
                    watch.upgrade().is_some(),
                    "thread {thread_index} round {round}: a live self-cycle must upgrade"
                );
                drop(record);
                if round % 25 == 0 {
                    collect_cycles();
                }
            }
        }));
    }
    for handle in handles {
        handle
            .join()
            .expect("a worker creating local cycles should finish without deadlock");
    }
    collect_cycles();
    let report = verification
        .finish()
        .unwrap_or_else(|report| panic!("parallel cycle cleanup leaked: {}", report.summary()));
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
