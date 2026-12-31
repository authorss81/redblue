//! Phase 341 — MEM-001 Layer 1 inline scalar audit and exit leak verifier.
//!
//! Scalars (`Number`, `YesNo`, `Nothing`, canonical NaN, `-0.0`, +/-Infinity
//! and exact 53-bit integers) must stay inside the eight-byte word: no heap
//! allocation and no `Arc` reference-count operation on construction, clone,
//! comparison or drop. The opt-in Lobster-style exit leak verifier must report
//! zero net leaked `CycleCell` nodes, `TAG_HEAP_INDIRECT` side-table entries and
//! detached `RegistrySlot`s for clean programs on both engines, and fail loudly
//! with exact per-kind counts on intentional leaks.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::mem::ManuallyDrop;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex, MutexGuard};

use redblue::{
    collect_cycles, leak_verification_rc_operations, leak_verification_snapshot, run_isolated_in,
    Error, Fields, LeakReport, LeakSnapshot, LeakVerification, Shared, Value, ValueKind,
};

static SERIAL: Mutex<()> = Mutex::new(());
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

fn serial() -> MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn number_bits(value: &Value) -> u64 {
    match value.kind() {
        ValueKind::Number(number) => number.to_bits(),
        other => panic!("expected a number, got {other:?}"),
    }
}

/// Runs `source` on the named engine, dropping the VM and the returned value
/// before returning the outcome so the caller can take a leak snapshot.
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

/// A record whose `self` field points at the same node, built through the
/// owned field map so copy-on-write cannot break the cycle.
fn self_cycle_record() -> (Value, redblue::intrusive::SharedWeak<Fields>) {
    let record = Value::record(Fields::new());
    let fields = match record.kind() {
        ValueKind::Record(fields) => fields,
        other => panic!("expected a record, got {other:?}"),
    };
    let watch = Shared::downgrade(&fields);
    let pointer = Shared::as_ptr(&fields) as *mut Fields;
    // SAFETY: this test is single-threaded, the map is not borrowed, and the
    // record owns the map; writing through it keeps the clone on the same node.
    unsafe {
        (*pointer).insert("self".to_string(), record.clone());
    }
    record.register_cycle_candidate();
    (record, watch)
}

#[test]
fn edge_scalar_paths_allocate_zero_and_perform_zero_rc_operations() {
    let _guard = serial();
    let verification = LeakVerification::start().expect("leak verifier window should open");
    let rc_before = leak_verification_rc_operations();
    let allocations_before = ALLOCATIONS.load(Ordering::SeqCst);

    TRACK_THIS_THREAD.with(|flag| flag.set(true));
    let comparisons = {
        let number = Value::Number(42.0);
        let number_clone = number.clone();
        let nan = Value::Number(f64::NAN);
        let nan_clone = nan.clone();
        let negative_zero = Value::Number(-0.0);
        let positive_zero = Value::Number(0.0);
        let infinity = Value::Number(f64::INFINITY);
        let negative_infinity = Value::Number(f64::NEG_INFINITY);
        let big = Value::Number((1u64 << 53) as f64);
        let from_number = Value::from_kind(ValueKind::Number(7.5));
        let flag_yes = Value::YesNo(true);
        let flag_no = Value::YesNo(false);
        let from_flag = Value::from_kind(ValueKind::YesNo(false));
        let nothing = Value::Nothing();
        let from_nothing = Value::from_kind(ValueKind::Nothing);

        let bits = [
            number_bits(&number),
            number_bits(&number_clone),
            number_bits(&nan),
            number_bits(&nan_clone),
            number_bits(&negative_zero),
            number_bits(&positive_zero),
            number_bits(&infinity),
            number_bits(&negative_infinity),
            number_bits(&big),
            number_bits(&from_number),
        ];
        let comparisons = [
            number == number_clone,
            number != nan,
            nan != nan_clone,
            negative_zero == positive_zero,
            number_bits(&negative_zero) == (-0.0_f64).to_bits(),
            matches!(infinity.kind(), ValueKind::Number(number) if number > 1e53)
                && matches!(big.kind(), ValueKind::Number(number) if number == 9007199254740992.0),
            matches!(negative_infinity.kind(), ValueKind::Number(number) if number.is_infinite() && number.is_sign_negative())
                && matches!(negative_zero.kind(), ValueKind::Number(number) if number == 0.0 && number.is_sign_negative()),
            flag_yes == Value::YesNo(true),
            flag_no == from_flag,
            nothing == from_nothing,
            nothing != number,
        ];
        assert_eq!(bits.len(), 10);
        comparisons
    };
    TRACK_THIS_THREAD.with(|flag| flag.set(false));
    let allocations_after = ALLOCATIONS.load(Ordering::SeqCst);
    let rc_after = leak_verification_rc_operations();
    let report = verification
        .finish()
        .unwrap_or_else(|report| panic!("scalar run leaked: {}", report.summary()));

    assert_eq!(
        allocations_after, allocations_before,
        "inline scalar construction, cloning, comparison and dropping must allocate nothing"
    );
    assert_eq!(
        rc_after, rc_before,
        "inline scalar operations must never touch heap reference counts"
    );
    assert!(
        comparisons.iter().all(|value| *value),
        "all scalar comparisons must preserve their structured meaning"
    );
    assert_eq!(report.net_live_nodes, 0, "{}", report.summary());

    // Positive control: the zero-allocation assertion above is only meaningful
    // if the logging allocator is actually armed for this thread.
    TRACK_THIS_THREAD.with(|flag| flag.set(true));
    let control_before = ALLOCATIONS.load(Ordering::SeqCst);
    let heap_control = Value::list(vec![Value::Number(1.0), Value::Number(2.0)]);
    let control_after = ALLOCATIONS.load(Ordering::SeqCst);
    TRACK_THIS_THREAD.with(|flag| flag.set(false));
    assert!(
        control_after > control_before,
        "constructing a heap Value with the tracking flag armed must increment ALLOCATIONS"
    );
    drop(heap_control);
}

#[test]
fn edge_overlapping_windows_keep_tracking_active_until_the_last_closes() {
    let _guard = serial();
    let outer = LeakVerification::start().expect("leak verifier window should open");
    let inner = LeakVerification::start().expect("leak verifier window should open");
    let (record, watch) = self_cycle_record();
    let leaked = ManuallyDrop::new(record);
    collect_cycles();

    let outer_report = outer
        .finish()
        .expect_err("the outer window must report the leaked cycle");
    assert_eq!(outer_report.net_live_nodes, 1, "{}", outer_report.summary());

    // The outer window has been dropped while the inner one is still open.
    // Tracking and the live-node map must stay intact for the inner window.
    let inner_report = inner
        .finish()
        .expect_err("the still-open inner window must also report the leak");
    assert_eq!(inner_report.net_live_nodes, 1, "{}", inner_report.summary());
    assert_eq!(
        inner_report.net_nodes_by_kind.get("record"),
        Some(&1),
        "{}",
        inner_report.summary()
    );

    let record = ManuallyDrop::into_inner(leaked);
    drop(record);
    collect_cycles();
    assert!(
        watch.upgrade().is_none(),
        "releasing the last external root must let the collector reclaim the cycle"
    );
}

#[test]
fn edge_sys_exit_zero_cannot_swallow_a_detected_leak() {
    let _guard = serial();
    let dir = Path::new("target/tmp/phase341");
    std::fs::create_dir_all(dir).expect("scratch directory");
    let path = dir.join("leaking_then_exit_zero.rbl");
    std::fs::write(
        &path,
        "set win to window.open(\"leak\", 1, 1)\nsys.exit(0)\n",
    )
    .expect("write leaking-and-exit scratch program");
    let path = path.to_string_lossy().into_owned();

    let leaked = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .env_remove("REDBLUE_LEAK_VERIFY")
        .args(["run", "--allow-window", "--leak-verify", &path])
        .output()
        .expect("rb run --allow-window --leak-verify should start");
    let stderr = String::from_utf8_lossy(&leaked.stderr);
    assert!(
        !leaked.status.success(),
        "a detected leak must fail even when the program requested sys.exit(0): {stderr}"
    );
    assert!(
        stderr.contains("Memory leak detected at exit"),
        "the leak message must be printed instead of swallowing it on sys.exit(0): {stderr}"
    );
}

#[test]
fn edge_rc_operation_counter_observes_heap_clones_and_drops() {
    let _guard = serial();
    let verification = LeakVerification::start().expect("leak verifier window should open");
    let before = leak_verification_rc_operations();
    let record = Value::record(Fields::new());
    let clone = record.clone();
    let after_clone = leak_verification_rc_operations();
    drop(clone);
    drop(record);
    let after_drop = leak_verification_rc_operations();
    let report = verification
        .finish()
        .unwrap_or_else(|report| panic!("clean heap allocation leaked: {}", report.summary()));

    assert!(
        after_clone > before,
        "heap clones must be visible to the RC-operation counter"
    );
    assert!(
        after_drop > after_clone,
        "heap drops must be visible to the RC-operation counter"
    );
    assert_eq!(report.net_live_nodes, 0, "{}", report.summary());
}

#[test]
fn edge_clean_programs_report_zero_leaks_on_both_engines() {
    let _guard = serial();
    let programs: &[(&str, bool)] = &[
        (
            "set x to 42\nset y to -0.0\nset z to x + y\n",
            true,
        ),
        (
            "set xs to [1, 2, 3]\nset r to {name: \"redblue\", values: xs}\n",
            true,
        ),
        (
            "to make_adder(x)\n    to add(y)\n        give back x + y\n    end\n    give back add\nend\nset add_tens to make_adder(10)\nset result to add_tens(5)\n",
            true,
        ),
        ("1 / 0", false),
    ];

    for (source, should_succeed) in programs {
        for engine in ["walker", "bytecode"] {
            let verification = LeakVerification::start().expect("leak verifier window should open");
            let outcome = run_engine(source, engine);
            collect_cycles();
            let report = verification.finish().unwrap_or_else(|report| {
                panic!("{engine} leaked running:\n{source}\n{}", report.summary())
            });

            assert_eq!(
                outcome.is_ok(),
                *should_succeed,
                "{engine} disagreed on whether the clean program succeeds: {outcome:?}"
            );
            assert_eq!(report.net_live_nodes, 0, "{}", report.summary());
            assert_eq!(report.net_indirect_entries, 0, "{}", report.summary());
            assert_eq!(
                report.net_detached_registry_slots,
                0,
                "{engine} left a detached RegistrySlot: {}",
                report.summary()
            );
            assert!(report.is_clean(), "{}", report.summary());
        }
    }
}

#[test]
fn edge_intentional_leaked_cycle_fails_with_exact_kind_breakdown() {
    let _guard = serial();
    let verification = LeakVerification::start().expect("leak verifier window should open");
    let (record, watch) = self_cycle_record();
    let leaked = ManuallyDrop::new(record);

    collect_cycles();
    let report = verification
        .finish()
        .expect_err("a held cycle must be reported as a non-zero net leak");
    let message = report
        .failure_message()
        .expect("a non-clean report must render a failure message");

    assert_eq!(
        report.net_live_nodes,
        1,
        "the leaked self-cycle is exactly one CycleCell node: {}",
        report.summary()
    );
    assert_eq!(
        report.net_nodes_by_kind.get("record"),
        Some(&1),
        "the breakdown must name the leaked node kind: {}",
        report.summary()
    );
    assert!(
        message.contains("Memory leak detected at exit")
            && message.contains("record=1")
            && message.contains("CycleCell nodes=1"),
        "failure must be loud and include the exact kind breakdown: {message}"
    );

    let record = ManuallyDrop::into_inner(leaked);
    drop(record);
    collect_cycles();
    assert!(
        watch.upgrade().is_none(),
        "releasing the last external root must let the collector reclaim the cycle"
    );
}

#[test]
fn edge_detached_registry_slot_is_reported_and_pruned_after_release() {
    let _guard = serial();
    let verification = LeakVerification::start().expect("leak verifier window should open");
    let transferred = std::thread::spawn(|| {
        let mut first = Value::record(Fields::new());
        let _ = first.set_field("a", Value::Number(1.0));
        let mut second = Value::record(Fields::new());
        let _ = second.set_field("b", Value::Number(2.0));
        drop(first);
        second
    })
    .join()
    .expect("the worker thread should finish");

    let report = verification
        .finish()
        .expect_err("a detached RegistrySlot retaining a live node must fail the verifier");
    let message = report
        .failure_message()
        .expect("a non-clean report must render a failure message");
    assert!(
        report.net_detached_registry_slots >= 1,
        "the exited worker's retained slot must be counted: {}",
        report.summary()
    );
    assert!(
        message.contains("detached RegistrySlot"),
        "the failure must name detached RegistrySlots: {message}"
    );

    drop(transferred);
    collect_cycles();
    assert_eq!(
        leak_verification_snapshot().detached_registry_slots,
        0,
        "collection after releasing the moved value must prune the detached slot"
    );
}

#[test]
fn failure_leak_report_rejects_unbalanced_indirect_and_detached_counts() {
    let _guard = serial();
    let baseline = LeakSnapshot::default();
    let current = LeakSnapshot {
        indirect_entries: 1,
        indirect_counter: 0,
        indirect_unbalanced: true,
        detached_registry_slots: 1,
        ..LeakSnapshot::default()
    };
    let report = LeakReport::between(baseline.clone(), current);
    let message = report
        .failure_message()
        .expect("an unbalanced indirect table or detached slot must fail");

    assert!(!report.is_clean());
    assert_eq!(report.net_indirect_entries, 1);
    assert_eq!(report.net_detached_registry_slots, 1);
    assert!(
        message.contains("TAG_HEAP_INDIRECT")
            && message.contains("unbalanced=true")
            && message.contains("detached RegistrySlot"),
        "the failure must name the unbalanced indirect side table and detached slot: {message}"
    );

    let clean = LeakReport::between(baseline.clone(), baseline);
    assert!(clean.is_clean());
    assert!(clean.failure_message().is_none());
}

#[test]
fn edge_cli_leak_verify_flag_and_env_run_clean_program() {
    let _guard = serial();
    let dir = Path::new("target/tmp/phase341");
    std::fs::create_dir_all(dir).expect("scratch directory");
    let path = dir.join("clean_leak_verify.rbl");
    std::fs::write(&path, "set x to 42\nset xs to [1, 2, 3]\n").expect("write scratch program");
    let path = path.to_string_lossy().into_owned();

    let flag = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(["run", "--leak-verify", &path])
        .output()
        .expect("rb run --leak-verify should start");
    assert!(
        flag.status.success(),
        "clean program with --leak-verify failed: {}",
        String::from_utf8_lossy(&flag.stderr)
    );

    let env_run = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .env("REDBLUE_LEAK_VERIFY", "1")
        .args(["run", &path])
        .output()
        .expect("rb run with REDBLUE_LEAK_VERIFY should start");
    assert!(
        env_run.status.success(),
        "clean program with REDBLUE_LEAK_VERIFY failed: {}",
        String::from_utf8_lossy(&env_run.stderr)
    );
}

#[test]
fn edge_leak_report_keeps_signed_deltas_consistent_with_snapshot_totals() {
    let _guard = serial();
    let baseline = LeakSnapshot {
        live_nodes: 3,
        nodes_by_kind: BTreeMap::from([("record", 2), ("list", 1)]),
        ..LeakSnapshot::default()
    };
    let current = LeakSnapshot {
        live_nodes: 4,
        nodes_by_kind: BTreeMap::from([("record", 1), ("list", 3)]),
        ..LeakSnapshot::default()
    };
    let report = LeakReport::between(baseline.clone(), current);

    assert_eq!(report.net_live_nodes, 1);
    assert_eq!(
        report.net_nodes_by_kind.get("record"),
        Some(&-1),
        "a kind that shrank must keep its negative delta: {}",
        report.summary()
    );
    assert_eq!(report.net_nodes_by_kind.get("list"), Some(&2));
    assert_eq!(
        report.net_live_nodes,
        report.net_nodes_by_kind.values().sum::<i64>(),
        "the signed total must agree with the per-kind deltas"
    );
    assert!(!report.is_clean());
    assert!(report.summary().contains("record=-1"));
    assert!(report
        .failure_message()
        .is_some_and(|message| message.contains("list=2")));

    let released = LeakSnapshot {
        live_nodes: 2,
        nodes_by_kind: BTreeMap::from([("record", 2)]),
        ..LeakSnapshot::default()
    };
    let cleanup = LeakReport::between(baseline, released);
    assert_eq!(cleanup.net_live_nodes, -1);
    assert_eq!(cleanup.net_nodes_by_kind.get("list"), Some(&-1));
    assert!(cleanup.is_clean(), "{}", cleanup.summary());
    assert!(cleanup.failure_message().is_none());
}

#[test]
fn edge_cli_leak_verify_reports_runtime_error_with_zero_leaks() {
    let _guard = serial();
    let dir = Path::new("target/tmp/phase341");
    std::fs::create_dir_all(dir).expect("scratch directory");
    let path = dir.join("runtime_error_leak_verify.rbl");
    std::fs::write(&path, "1 / 0\n").expect("write runtime-error scratch program");
    let path = path.to_string_lossy().into_owned();

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .env_remove("REDBLUE_LEAK_VERIFY")
        .args(["run", "--leak-verify", &path])
        .output()
        .expect("rb run --leak-verify should start");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "a runtime error under --leak-verify must still exit non-zero: {stderr}"
    );
    assert!(
        stderr.contains("Division by zero"),
        "the original runtime diagnostic must be preserved: {stderr}"
    );
    assert!(
        !stderr.contains("Memory leak detected at exit"),
        "a clean runtime error must not fabricate a leak message: {stderr}"
    );
}

#[test]
fn edge_cli_leak_verify_reports_runtime_error_and_leak_together() {
    let _guard = serial();
    let dir = Path::new("target/tmp/phase341");
    std::fs::create_dir_all(dir).expect("scratch directory");
    let path = dir.join("runtime_error_and_leak.rbl");
    // `sys.exit(7)` records a requested status, but the catch recovers so the
    // program can fail with a real runtime diagnostic while still leaking.
    // The combined error-and-leak arm must report both diagnostics and exit
    // with the error status (1), not the stale requested status (7).
    std::fs::write(
        &path,
        "set win to window.open(\"leak\", 1, 1)\n\
         try\n\
             sys.exit(7)\n\
         catch failure\n\
             1 / 0\n\
         end\n",
    )
    .expect("write runtime-error-and-leak scratch program");
    let path = path.to_string_lossy().into_owned();

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .env_remove("REDBLUE_LEAK_VERIFY")
        .args(["run", "--allow-window", "--leak-verify", &path])
        .output()
        .expect("rb run --leak-verify should start");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(1),
        "the error status must win over the requested sys.exit(7): {stderr}"
    );
    assert!(
        stderr.contains("Division by zero"),
        "the original runtime diagnostic must be preserved: {stderr}"
    );
    assert!(
        stderr.contains("Memory leak detected at exit"),
        "the detected leak must also be reported alongside the runtime error: {stderr}"
    );
}

#[test]
fn edge_cli_leak_verify_flag_and_env_fail_loudly_on_leak() {
    let _guard = serial();
    let dir = Path::new("target/tmp/phase341");
    std::fs::create_dir_all(dir).expect("scratch directory");
    let path = dir.join("leaking_window_handle.rbl");
    std::fs::write(&path, "set win to window.open(\"leak\", 1, 1)\n")
        .expect("write leaking scratch program");
    let path = path.to_string_lossy().into_owned();

    let without_opt_in = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .env_remove("REDBLUE_LEAK_VERIFY")
        .args(["run", "--allow-window", &path])
        .output()
        .expect("rb run --allow-window should start");
    assert!(
        without_opt_in.status.success(),
        "leaking program without the opt-in verifier must still run: {}",
        String::from_utf8_lossy(&without_opt_in.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&without_opt_in.stderr).contains("Memory leak detected at exit"),
        "without opt-in the verifier must stay silent"
    );

    let flag = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .env_remove("REDBLUE_LEAK_VERIFY")
        .args(["run", "--allow-window", "--leak-verify", &path])
        .output()
        .expect("rb run --leak-verify should start");
    let flag_stderr = String::from_utf8_lossy(&flag.stderr);
    assert!(
        !flag.status.success(),
        "--leak-verify must exit non-zero on a leaked handle: {flag_stderr}"
    );
    assert!(
        flag_stderr.contains("Memory leak detected at exit"),
        "--leak-verify must fail loudly with the leak message: {flag_stderr}"
    );

    let env_run = std::process::Command::new(env!("CARGO_BIN_EXE_rb"))
        .env("REDBLUE_LEAK_VERIFY", "1")
        .args(["run", "--allow-window", &path])
        .output()
        .expect("rb run with REDBLUE_LEAK_VERIFY should start");
    let env_stderr = String::from_utf8_lossy(&env_run.stderr);
    assert!(
        !env_run.status.success(),
        "REDBLUE_LEAK_VERIFY must exit non-zero on a leaked handle: {env_stderr}"
    );
    assert!(
        env_stderr.contains("Memory leak detected at exit"),
        "REDBLUE_LEAK_VERIFY must fail loudly with the leak message: {env_stderr}"
    );
}

#[test]
fn edge_clean_staged_slot_reports_zero_after_drop_and_collection() {
    let _guard = serial();
    let verification = LeakVerification::start().expect("leak verifier window should open");
    let mut record = Value::record(Fields::new());
    assert!(record.set_field("value", Value::Number(1.0)));
    drop(record);
    collect_cycles();
    let report = verification
        .finish()
        .unwrap_or_else(|report| panic!("a clean record write leaked: {}", report.summary()));
    assert!(report.is_clean(), "{}", report.summary());
}

#[test]
fn edge_same_kind_release_plus_leak_is_not_masked_by_zero_signed_net() {
    let _guard = serial();
    let verification = LeakVerification::start().expect("leak verifier window should open");

    let baseline_record = Value::record(Fields::new());
    let baseline = verification.snapshot();
    assert_eq!(baseline.live_nodes, 1, "one baseline record must be live");

    drop(baseline_record);
    collect_cycles();

    let (leaked_record, watch) = self_cycle_record();
    let leaked = ManuallyDrop::new(leaked_record);
    collect_cycles();
    let current = verification.snapshot();
    let report = LeakReport::between(baseline, current);

    assert_eq!(
        report.net_live_nodes,
        0,
        "replacing a baseline record with a leaked record has a zero signed net: {}",
        report.summary()
    );
    assert_eq!(report.new_live_nodes, 1, "{}", report.summary());
    assert_eq!(
        report.new_live_nodes_by_kind.get("record"),
        Some(&1),
        "{}",
        report.summary()
    );
    assert!(
        !report.is_clean(),
        "a same-kind replacement leak must not be masked by signed deltas: {}",
        report.summary()
    );
    let message = report
        .failure_message()
        .expect("the masked leak must still produce a failure message");
    assert!(
        message.contains("record=1"),
        "the failure must still name the leaked kind: {message}"
    );

    let record = ManuallyDrop::into_inner(leaked);
    drop(record);
    collect_cycles();
    assert!(
        watch.upgrade().is_none(),
        "releasing the replacement cycle must allow collection"
    );
    verification
        .finish()
        .unwrap_or_else(|report| panic!("cleaned-up window must be clean: {}", report.summary()));
}

#[test]
fn edge_concurrent_window_from_another_thread_is_refused_without_breaking_nesting() {
    let _guard = serial();
    let owner = LeakVerification::start().expect("owner window should open");

    let refused = std::thread::spawn(|| {
        LeakVerification::start()
            .map(drop)
            .map_err(|error| error.to_string())
    })
    .join()
    .expect("the competing thread should finish");
    let error = refused.expect_err("a second thread must not open a concurrent window");
    assert!(
        error.contains("LeakVerification window"),
        "the refusal must explain the single-owner window constraint: {error}"
    );

    let nested = LeakVerification::start().expect("nested window on the owner thread should open");
    drop(nested);
    drop(owner);

    let reopened = LeakVerification::start().expect("the window should reopen after release");
    drop(reopened);
}

#[test]
fn failure_report_treats_only_new_indirect_imbalance_and_identity_additions_as_leaks() {
    let _guard = serial();
    let baseline = LeakSnapshot {
        live_nodes: 1,
        nodes_by_kind: BTreeMap::from([("record", 1)]),
        live_node_ids: BTreeSet::from([10]),
        live_node_kinds: BTreeMap::from([(10, "record")]),
        indirect_entry_ids: BTreeSet::from([7]),
        detached_registry_slot_ids: BTreeSet::from([3]),
        indirect_entries: 1,
        indirect_counter: 1,
        indirect_unbalanced: true,
        detached_registry_slots: 1,
    };
    let current = LeakSnapshot {
        live_nodes: 1,
        nodes_by_kind: BTreeMap::from([("record", 1)]),
        live_node_ids: BTreeSet::from([11]),
        live_node_kinds: BTreeMap::from([(11, "record")]),
        indirect_entry_ids: BTreeSet::from([8]),
        detached_registry_slot_ids: BTreeSet::from([4]),
        indirect_entries: 1,
        indirect_counter: 1,
        indirect_unbalanced: true,
        detached_registry_slots: 1,
    };
    let report = LeakReport::between(baseline.clone(), current);

    assert_eq!(report.net_live_nodes, 0);
    assert_eq!(report.new_live_nodes, 1);
    assert_eq!(report.new_indirect_entries, 1);
    assert_eq!(report.new_detached_registry_slots, 1);
    assert!(
        !report.indirect_unbalanced,
        "a pre-existing imbalance must not be reported as new"
    );
    assert!(
        !report.is_clean(),
        "identity replacements must fail even when every signed net is zero: {}",
        report.summary()
    );

    let still_unbalanced = LeakReport::between(baseline.clone(), baseline.clone());
    assert!(
        still_unbalanced.is_clean(),
        "a pre-existing imbalance alone must not fail an otherwise clean window: {}",
        still_unbalanced.summary()
    );

    let balanced_baseline = LeakSnapshot {
        indirect_unbalanced: false,
        ..baseline.clone()
    };
    let newly_unbalanced = LeakSnapshot {
        indirect_unbalanced: true,
        ..baseline
    };
    let imbalance_report = LeakReport::between(balanced_baseline, newly_unbalanced);
    assert!(imbalance_report.indirect_unbalanced);
    assert!(!imbalance_report.is_clean());
}

#[test]
fn edge_worker_mutating_node_while_owner_snapshots_is_safe() {
    let _guard = serial();
    let verification = LeakVerification::start().expect("leak verifier window should open");
    let mut value = Value::record(Fields::new());
    assert!(value.set_field("seed", Value::Number(0.0)));

    let start = Arc::new(Barrier::new(2));
    let stop = Arc::new(AtomicBool::new(false));
    let mutations = Arc::new(AtomicUsize::new(0));
    let worker_start = Arc::clone(&start);
    let worker_stop = Arc::clone(&stop);
    let worker_mutations = Arc::clone(&mutations);

    let worker = std::thread::spawn(move || {
        worker_start.wait();
        let mut round = 0usize;
        while !worker_stop.load(Ordering::Acquire) {
            let mut write = value.kind_mut();
            *write = if round % 2 == 0 {
                ValueKind::Text(format!("worker-{round}").into())
            } else {
                ValueKind::Builtin(format!("worker-{round}"))
            };
            drop(write);
            worker_mutations.fetch_add(1, Ordering::Release);
            round += 1;
        }
        value
    });

    start.wait();
    for _ in 0..256 {
        let snapshot = verification.snapshot();
        for kind in snapshot.nodes_by_kind.keys() {
            assert!(
                matches!(
                    *kind,
                    "nothing"
                        | "number"
                        | "text"
                        | "yes/no"
                        | "list"
                        | "record"
                        | "object"
                        | "function"
                        | "builtin"
                        | "date"
                        | "duration"
                        | "decimal"
                        | "bigint"
                ),
                "snapshot observed an invalid node kind: {kind}"
            );
        }
    }
    stop.store(true, Ordering::Release);
    let value = worker.join().expect("mutating worker should finish");
    assert!(
        mutations.load(Ordering::Acquire) > 0,
        "the worker must have mutated the shared value while the owner was snapshotting"
    );

    drop(value);
    collect_cycles();
    let report = verification.finish().unwrap_or_else(|report| {
        panic!(
            "concurrent node mutations during snapshots leaked: {}",
            report.summary()
        )
    });
    assert!(report.is_clean(), "{}", report.summary());
}

#[test]
fn edge_mutated_fresh_node_is_untracked_until_kind_mut_drops() {
    let _guard = serial();
    let verification = LeakVerification::start().expect("leak verifier window should open");
    let mut value = Value::record(Fields::new());
    let before = verification.snapshot();
    assert_eq!(
        before.nodes_by_kind.get("record"),
        Some(&1),
        "the freshly constructed record node must be tracked: {before:?}"
    );

    {
        let mut write = value.kind_mut();
        *write = ValueKind::Builtin("pending".to_string());
        let during = verification.snapshot();
        assert_eq!(
            during.live_nodes,
            0,
            "a fresh node being mutated must not be visible to a concurrent snapshot: {}",
            during.live_node_kinds.len()
        );
        assert!(
            !during.nodes_by_kind.contains_key("builtin"),
            "a fresh node being mutated must not be counted by kind before its guard drops"
        );
    }

    let after = verification.snapshot();
    assert_eq!(
        after.nodes_by_kind.get("builtin"),
        Some(&1),
        "the completed mutation must be published once the guard drops"
    );
    drop(value);
    collect_cycles();
    let report = verification
        .finish()
        .unwrap_or_else(|report| panic!("completed mutation leaked: {}", report.summary()));
    assert!(report.is_clean(), "{}", report.summary());
}

#[test]
fn edge_worker_mutation_during_finish_reports_leaked_node() {
    let _guard = serial();
    let verification = LeakVerification::start().expect("leak verifier window should open");
    let leaked = ManuallyDrop::new(Value::record(Fields::new()));
    let mut value = Value::Text("ready");

    let start = Arc::new(Barrier::new(2));
    let stop = Arc::new(AtomicBool::new(false));
    let worker_start = Arc::clone(&start);
    let worker_stop = Arc::clone(&stop);
    let worker = std::thread::spawn(move || {
        worker_start.wait();
        let mut round = 0usize;
        while !worker_stop.load(Ordering::Acquire) {
            let mut write = value.kind_mut();
            *write = if round % 2 == 0 {
                ValueKind::Text(format!("finish-{round}").into())
            } else {
                ValueKind::Builtin(format!("finish-{round}"))
            };
            drop(write);
            round += 1;
        }
        value
    });

    start.wait();
    for _ in 0..64 {
        let _ = verification.snapshot();
    }
    let report = verification
        .finish()
        .expect_err("a live record node during concurrent worker mutations must be reported");
    stop.store(true, Ordering::Release);
    let value = worker.join().expect("mutating worker should finish");
    drop(value);
    assert_eq!(
        report.new_live_nodes_by_kind.get("record"),
        Some(&1),
        "the leaked record must still be counted exactly once: {}",
        report.summary()
    );
    assert!(
        report.new_live_nodes >= 1,
        "the report must include the new live node identity: {}",
        report.summary()
    );

    drop(ManuallyDrop::into_inner(leaked));
    collect_cycles();
}
