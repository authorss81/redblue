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
use std::sync::Arc;

use redblue::intrusive::SharedWeak;
use redblue::parser::Stmt;
use redblue::{
    buffered_purple_addresses, collect_cycles, purple_root_address, run_isolated_in,
    thread_purple_roots_buffered, Error, Fields, FunctionBody, FunctionValue, LeakVerification,
    Shared, Value, ValueKind,
};

fn serial() -> redblue::CycleTestLock {
    redblue::cycle_test_lock()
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
            (
                "set target to {a: 1}\nset w to weak(target)\nsay weak(w)",
                "weak",
            ),
            ("say weak(to_text)", "weak"),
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
    let record_address = purple_root_address(&record).expect("heap value");
    assert!(
        buffered_purple_addresses().contains(&record_address),
        "a mutation on this thread must buffer a purple root"
    );
    let worker_visible =
        std::thread::spawn(move || buffered_purple_addresses().contains(&record_address))
            .join()
            .expect("probe thread should finish");
    assert!(
        !worker_visible,
        "a fresh thread must not observe another thread's private purple root"
    );

    drop(record);
    collect_cycles();
    assert_eq!(
        thread_purple_roots_buffered(),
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

#[test]
fn edge_weak_stored_in_record_and_list_does_not_retain_target() {
    let _guard = serial();
    collect_cycles();
    let source = r#"
to snapshot()
    set target to {name: "held", values: [1, 2, 3]}
    set handle to weak(target)
    set holder to {one: handle, many: [handle, handle]}
    set alias to holder.one
    set target to nothing
    say is_alive(alias)
    say is_alive(holder.many[0])
    say type_of(upgrade(alias))
    say alias is holder.many[1]
    give back holder
end
set kept to snapshot()
set kept_weak to kept.one
say is_alive(kept_weak)
say type_of(upgrade(kept_weak))
say length of kept.many
"#;

    for engine in ["walker", "bytecode"] {
        let output = run_source(source, engine)
            .unwrap_or_else(|error| panic!("{engine} nested weak container failed: {error}"));
        assert_eq!(
            output, "no\nno\nnothing\nyes\nno\nnothing\n2",
            "{engine} weak container output is wrong"
        );
    }

    let verification = LeakVerification::start().expect("leak verifier window should open");
    let target = Value::list(vec![Value::Number(1.0)]);
    let weak = target.downgrade().expect("list is heap-backed");
    let holder = Value::list(vec![Value::Weak(weak.clone()), Value::Weak(weak.clone())]);
    drop(target);
    assert!(
        !weak.is_alive(),
        "a list of weak handles must not keep its target alive"
    );
    assert!(weak.upgrade().is_none());
    drop(holder);
    drop(weak);
    collect_cycles();
    let report = verification
        .finish()
        .unwrap_or_else(|report| panic!("container weak cleanup leaked: {}", report.summary()));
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
fn edge_using_closes_on_skip_and_nested_error_paths() {
    let _guard = serial();
    collect_cycles();
    let source = r#"
for each n in [1, 2, 3]
    using {close: to () say "skip-close" end} as r then
        say n
        if n is 2 then
            skip
        end
        say "after"
    end
end

to nested()
    using {close: to () say "outer-close" end} as a then
        try
            using {close: to () say "inner-close" end} as b then
                say 1 / 0
            end
        catch error
            say "caught"
        end
        say "still-open"
    end
end
nested()
"#;
    let expected = "1\nafter\nskip-close\n2\nskip-close\n3\nafter\nskip-close\ninner-close\ncaught\nstill-open\nouter-close";
    for engine in ["walker", "bytecode"] {
        let output = run_source(source, engine)
            .unwrap_or_else(|error| panic!("{engine} using skip/error path failed: {error}"));
        assert_eq!(output, expected, "{engine} cleanup output is wrong");
    }
    collect_cycles();
}

#[test]
fn failure_weak_upgraded_values_are_not_accepted_as_weak_handles() {
    let _guard = serial();
    for engine in ["walker", "bytecode"] {
        for (source, needle) in [
            (
                "set target to {a: 1}\nset w to weak(target)\nset strong to upgrade(w)\nsay is_alive(strong)",
                "is_alive",
            ),
            (
                "set target to [1, 2]\nset w to weak(target)\nsay upgrade(upgrade(w))",
                "upgrade",
            ),
            (
                "set target to \"text\"\nset w to weak(target)\nsay is_alive(upgrade(w))",
                "is_alive",
            ),
        ] {
            let error = run_source(source, engine)
                .expect_err("an upgraded strong value must be refused by weak builtins");
            assert!(
                error.to_string().contains(needle),
                "{engine} error for `{source}` should name `{needle}`: {error}"
            );
        }
    }
    collect_cycles();
}

#[test]
fn edge_weak_empty_text_and_singleton_containers() {
    let _guard = serial();
    collect_cycles();
    let source = r#"
set empty_text to ""
set text_weak to weak(empty_text)
say is_alive(text_weak)
say length of upgrade(text_weak)
set single to [42]
set single_weak to weak(single)
say is_alive(single_weak)
say upgrade(single_weak)[0]
set single to nothing
say is_alive(single_weak)
say type_of(upgrade(single_weak))
"#;
    for engine in ["walker", "bytecode"] {
        let output = run_source(source, engine)
            .unwrap_or_else(|error| panic!("{engine} weak empty/singleton failed: {error}"));
        assert_eq!(
            output, "yes\n0\nyes\n42\nno\nnothing",
            "{engine} empty/singleton weak output is wrong"
        );
    }
    collect_cycles();
}

#[test]
fn edge_weak_leaf_and_function_targets_stay_alive_until_last_owner_drops() {
    let _guard = serial();
    let source = r#"
set d to time.date(2024, 1, 1)
set dw to weak(d)
say is_alive(dw)
say upgrade(dw) is time.date(2024, 1, 1)
set d to nothing
say is_alive(dw)
say type_of(upgrade(dw))

set dur to time.duration(90)
set durw to weak(dur)
say is_alive(durw)
say upgrade(durw) is time.duration(90)
set dur to nothing
say is_alive(durw)
say type_of(upgrade(durw))

set dec to decimal.from_text("1.25")
set decw to weak(dec)
say is_alive(decw)
say upgrade(decw) is decimal.from_text("1.25")
set dec to nothing
say is_alive(decw)
say type_of(upgrade(decw))

set big to bigint.from_text("9007199254740993")
set bigw to weak(big)
say is_alive(bigw)
say upgrade(bigw) is bigint.from_text("9007199254740993")
set big to nothing
say is_alive(bigw)
say type_of(upgrade(bigw))

set fn to to (x) give back x * 2 end
set fnw to weak(fn)
say is_alive(fnw)
set up to upgrade(fnw)
say up(21)
set fn to nothing
set up to nothing
say is_alive(fnw)
say type_of(upgrade(fnw))
"#;
    let expected = "yes\nyes\nno\nnothing\nyes\nyes\nno\nnothing\n\
                    yes\nyes\nno\nnothing\nyes\nyes\nno\nnothing\nyes\n42\nno\nnothing";
    for engine in ["walker", "bytecode"] {
        let output = run_source(source, engine)
            .unwrap_or_else(|error| panic!("{engine} leaf weak target failed: {error}"));
        assert_eq!(
            output, expected,
            "{engine} leaf/function weak output is wrong"
        );
    }
    collect_cycles();
}

#[test]
fn edge_weak_display_truthiness_and_json_failure_on_both_engines() {
    let _guard = serial();
    let source = r#"
set live to {name: "x"}
set w to weak(live)
say w
say to_text(w)
if w then say "live-truthy" else say "live-falsy" end
try
    json.stringify(w)
catch error
    say "json-live-refused"
end
set live to nothing
say is_alive(w)
say w
if w then say "dead-truthy" else say "dead-falsy" end
try
    json.stringify(w)
catch error
    say "json-dead-refused"
end
"#;
    let expected = "weak(yes)\nweak(yes)\nlive-truthy\njson-live-refused\n\
                    no\nweak(no)\ndead-falsy\njson-dead-refused";
    for engine in ["walker", "bytecode"] {
        let output = run_source(source, engine)
            .unwrap_or_else(|error| panic!("{engine} weak display/truthiness failed: {error}"));
        assert_eq!(
            output, expected,
            "{engine} weak display/truthiness/json output is wrong"
        );
    }
    collect_cycles();
}

#[test]
fn edge_weak_target_stays_alive_attached_across_language_mutations() {
    let _guard = serial();
    let source = r#"
set r to {x: 1}
set rw to weak(r)
set r.x to 2
say is_alive(rw)
say upgrade(rw).x

set alias to r
set rw2 to weak(r)
set r.x to 3
say is_alive(rw2)
say upgrade(rw2).x
say alias.x
say r.x

set xs to [1]
set xw to weak(xs)
append("xs", 2)
say is_alive(xw)
say upgrade(xw)[1]

set ys to [3]
set yw to weak(ys)
set ys to push(ys, 4)
say is_alive(yw)
say upgrade(yw)[1]

object Box
    has value default 1
end
set bw to weak(Box)
set Box.value to 9
say is_alive(bw)
say upgrade(bw).value
"#;
    let expected = "yes\n2\nyes\n2\n2\n3\nyes\n2\nyes\n4\nyes\n9";
    for engine in ["walker", "bytecode"] {
        let output = run_source(source, engine)
            .unwrap_or_else(|error| panic!("{engine} weak-under-mutation program failed: {error}"));
        assert_eq!(
            output, expected,
            "{engine} weak target must stay attached across language-visible mutations"
        );
    }
    collect_cycles();
}

#[test]
fn edge_set_property_preserves_weak_target_identity() {
    let _guard = serial();
    let source = r#"
set r to {f: 1}
set w to weak(r)
set r.f to 2
say is_alive(w)
say upgrade(w) is r
say upgrade(w).f
"#;
    for engine in ["walker", "bytecode"] {
        let output = run_source(source, engine)
            .unwrap_or_else(|error| panic!("{engine} set-property weak identity failed: {error}"));
        assert_eq!(
            output, "yes\nyes\n2",
            "{engine} in-place field write must keep the weak handle attached to the same node"
        );
    }
    collect_cycles();
}

#[test]
fn failure_set_property_on_constant_refuses_on_both_engines() {
    let _guard = serial();
    for (label, source) in [
        (
            "program constant",
            "constant c to {x: 1}\nset c.x to 2\nsay c.x\n",
        ),
        (
            "module-body constant",
            "module M\n    constant c to {x: 1}\nend\nset c.x to 2\nsay c.x\n",
        ),
        (
            "field write inside module body",
            "module M\n    constant c to {x: 1}\n    set c.x to 2\nend\nsay c.x\n",
        ),
        (
            "program constant field write inside module body",
            "constant c to {x: 1}\nmodule M\n    set c.x to 2\nend\nsay c.x\n",
        ),
    ] {
        for engine in ["walker", "bytecode"] {
            let error = run_source(source, engine)
                .expect_err("a field write through a constant must be refused, not mutate it");
            assert!(
                error.to_string().contains("Cannot assign to constant 'c'"),
                "{engine} error must name the constant refusal for {label}: {error}"
            );
        }
    }
    collect_cycles();
}

#[test]
fn edge_weak_upgrade_retries_transient_writer_under_parallel_mutation() {
    let _guard = serial();
    collect_cycles();
    let source = r#"
set weak_channel to new channel
set ready_channel to new channel
set done_channel to new channel

to owner()
    set round to 0
    repeat
        set round to round + 1
        set payload to {value: 0}
        send weak(payload) to weak_channel
        receive from ready_channel
        set i to 0
        repeat
            set i to i + 1
            set payload.value to i
        until i is 400
        receive from done_channel
    until round is 10
    give back "owner"
end

to reader()
    set completed to 0
    set round to 0
    repeat
        set round to round + 1
        set w to receive from weak_channel
        send "ready" to ready_channel
        set attempts to 0
        repeat
            set attempts to attempts + 1
            set up to upgrade(w)
            set up to nothing
        until attempts is 2000
        send "done" to done_channel
        set completed to completed + 1
    until round is 10
    give back completed
end

set outcomes to parallel.run([owner, reader])
say outcomes[0]
say to_text(outcomes[1])
"#;
    // A long-held exclusive write may legally make `upgrade` answer nothing
    // while `is_alive` still answers yes (SPEC.md, Weak references), so the
    // concurrent reader must not assert an exact count of transient answers.
    // It only drives repeated upgrades under mutation and asserts that every
    // round completes without deadlock; the bounded retry window itself is
    // pinned deterministically by the host exclusive-writer guard tests.
    for engine in ["walker", "bytecode"] {
        let output = run_source(source, engine).unwrap_or_else(|error| {
            panic!("{engine} parallel weak-upgrade race program failed: {error}")
        });
        assert_eq!(
            output, "owner\n10",
            "{engine} parallel weak-upgrade readers must finish every round without deadlock"
        );
    }
    collect_cycles();
}

#[test]
fn edge_weak_downgrade_predicate_debug_and_grouping_order() {
    let _guard = serial();
    collect_cycles();

    let record = Value::record(Fields::new());
    let weak = record.downgrade().expect("a record is a legal weak target");
    assert_eq!(
        format!("{weak:?}"),
        "weak(yes)",
        "Debug for a live WeakValue must match its Display spelling"
    );
    let wrapped = Value::Weak(weak.clone());
    assert_eq!(format!("{wrapped}"), "weak(yes)");
    assert!(
        Value::Builtin("weak".to_string()).downgrade().is_none(),
        "a builtin is not a legal weak target"
    );
    assert!(
        wrapped.downgrade().is_none(),
        "a weak handle is not a legal weak target"
    );
    for scalar in [Value::Nothing(), Value::Number(1.0), Value::YesNo(true)] {
        assert!(
            scalar.downgrade().is_none(),
            "an inline scalar has no allocation header to point at"
        );
    }
    drop(record);
    assert_eq!(
        format!("{weak:?}"),
        "weak(no)",
        "Debug for a dead WeakValue must match its Display spelling"
    );
    assert_eq!(format!("{wrapped}"), "weak(no)");

    let source = r#"
set a to {name: "a"}
set b to {name: "b"}
set wa to weak(a)
set wb to weak(b)
set groups to groupby([wb, wa, wb])
say length of groups
say groups[0].key is wb
say groups[0].items[1] is wb
say groups[1].key is wa
say length of groups[1].items
set counts to collections.counter([wb, wa, wb])
say counts.counts[0][0] is wb
say counts.counts[0][1]
say counts.counts[1][0] is wa
"#;
    let expected = "2\nyes\nyes\nyes\n1\nyes\n2\nyes";
    for engine in ["walker", "bytecode"] {
        let output = run_source(source, engine)
            .unwrap_or_else(|error| panic!("{engine} weak grouping program failed: {error}"));
        assert_eq!(
            output, expected,
            "{engine} weak grouping must keep first-appearance input order"
        );
    }
    collect_cycles();
}
