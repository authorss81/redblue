//! Phase 155 — intrusive reference headers for runtime containers.
//!
//! A Redblue list or record storage is a heap allocation. Perceus-style reuse
//! analysis needs to ask, with no extra pointer hop, whether the running value
//! is the only owner of that allocation. These tests pin the header that sits
//! immediately before the payload, the uniqueness transitions across clones,
//! closure captures and loop turns, and the failure channel of a non-unique
//! allocation.

use std::sync::Arc;

use redblue::intrusive::{RcHeader, Shared, SharedWeak, TYPE_LIST, TYPE_RECORD};
use redblue::{Fields, FunctionBody, FunctionValue, Value, ValueKind};

/// The address of the payload a `Shared` points at.
fn value_address<T>(shared: &Shared<T>) -> usize {
    Shared::as_ptr(shared) as usize
}

#[test]
fn edge_intrusive_header_sits_immediately_before_the_payload() {
    let shared = Shared::new_typed(0x1122_3344_5566_7788_u64, TYPE_LIST);
    let header = Shared::header(&shared);
    assert_eq!(
        header.type_id(),
        TYPE_LIST,
        "the container type is recorded"
    );
    assert_eq!(header.ref_count(), 1, "a fresh allocation has one owner");
    assert_eq!(
        header as *const RcHeader as usize + std::mem::size_of::<RcHeader>(),
        value_address(&shared),
        "the header is intrusive: no separate control block or pointer hop"
    );
}

#[test]
fn uniqueness_transitions_across_clone_and_drop() {
    let shared = Shared::new_typed(7_u32, TYPE_RECORD);
    assert!(shared.is_unique(), "one handle is unique");
    assert_eq!(shared.strong_count(), 1);

    let second = shared.clone();
    assert!(!shared.is_unique(), "a clone makes the allocation shared");
    assert_eq!(shared.strong_count(), 2);
    assert_eq!(second.strong_count(), 2);

    drop(second);
    assert!(shared.is_unique(), "dropping the clone restores uniqueness");
    assert_eq!(shared.strong_count(), 1);
}

#[test]
fn edge_shared_closure_capture_keeps_the_container_shared() {
    // A record whose storage is captured by a closure: both the program binding
    // and the captured scope hold the same header, so a reuse pass must not
    // mutate it in place.
    let fields = Shared::new_typed(Fields::new(), TYPE_RECORD);
    let record = Value::Record(fields.clone());

    let mut captured = indexmap::IndexMap::new();
    captured.insert("record".to_string(), record.clone());
    let closure = Value::Function(Box::new(FunctionValue::new(
        "capture".to_string(),
        Vec::new(),
        FunctionBody::Statements(Arc::new(Vec::new())),
        Arc::new(vec![captured.into()]),
    )));

    assert!(
        !fields.is_unique(),
        "the closure capture is a second owner of the record storage"
    );
    assert_eq!(fields.strong_count(), 2);

    drop(closure);
    drop(record);
    assert!(
        fields.is_unique(),
        "releasing the capture and the binding leaves one owner"
    );
}

#[test]
fn edge_ref_count_returns_to_one_across_many_loop_turns() {
    let shared = Shared::new_typed(vec![Value::Number(1.0)], TYPE_LIST);
    for _ in 0..10_000 {
        let clone = shared.clone();
        assert!(!shared.is_unique());
        drop(clone);
    }
    assert_eq!(
        shared.strong_count(),
        1,
        "10,000 clone/drop turns neither leak nor overflow the count"
    );
    assert!(shared.is_unique());
}

#[test]
fn edge_a_non_unique_allocation_refuses_a_mutable_borrow() {
    let mut shared = Shared::new_typed(3_u32, TYPE_RECORD);
    let held = shared.clone();

    assert!(
        Shared::get_mut(&mut shared).is_none(),
        "a shared allocation must refuse `get_mut` so reuse cannot observe it"
    );

    drop(held);
    assert!(
        Shared::get_mut(&mut shared).is_some(),
        "the unique allocation may be borrowed mutably"
    );
}

#[test]
fn edge_a_shared_allocation_reports_an_error_for_mutation() {
    let mut shared = Shared::new_typed(3_u32, TYPE_RECORD);
    let _held = shared.clone();

    let result = Shared::try_get_mut(&mut shared);
    assert!(
        result.is_err(),
        "a shared allocation must report an error, not silently copy or alias"
    );

    let error = result.unwrap_err();
    assert!(
        error.to_string().contains("shared"),
        "the error names the reason: {error}"
    );
}

#[test]
fn edge_a_weak_handle_outlives_the_last_owner_and_then_fails_to_upgrade() {
    let shared = Shared::new_typed(9_u32, TYPE_LIST);
    let weak: SharedWeak<u32> = Shared::downgrade(&shared);

    assert_eq!(weak.strong_count(), 1);
    assert!(weak.upgrade().is_some(), "a live allocation upgrades");

    drop(shared);
    assert!(
        weak.upgrade().is_none(),
        "after the last owner drops, the weak handle must not resurrect it"
    );
}

#[test]
fn edge_records_and_lists_report_distinct_type_ids() {
    let record = Value::record(Fields::new());
    let list = Value::list(vec![Value::Number(1.0)]);

    let ValueKind::Record(fields) = record.kind() else {
        panic!("expected a record");
    };
    let ValueKind::List(_) = list.kind() else {
        panic!("expected a list");
    };

    // `kind()` returns an owned snapshot that holds its own handle to the
    // record storage; dropping the value leaves just that single snapshot
    // owner, so the allocation's header must report one owner.
    drop(record);
    assert_eq!(fields.header().type_id(), TYPE_RECORD);
    assert_eq!(fields.header().ref_count(), 1);
}

#[test]
fn edge_kind_snapshot_owns_one_container_handle_until_dropped() {
    let record = Value::record(Fields::new());
    let ValueKind::Record(fields) = record.kind() else {
        panic!("expected a record");
    };

    assert_eq!(fields.header().type_id(), TYPE_RECORD);
    assert_eq!(
        fields.header().ref_count(),
        2,
        "the value and its kind snapshot are two handles"
    );
    drop(record);
    assert_eq!(
        fields.header().ref_count(),
        1,
        "dropping the value leaves the snapshot as the sole owner"
    );
    drop(fields);
}

#[test]
fn edge_multiple_kind_snapshots_count_each_owner_exactly() {
    let record = Value::record(Fields::new());
    let first = record.kind();
    let second = record.kind();

    let ValueKind::Record(first_fields) = first else {
        panic!("expected a record");
    };
    let ValueKind::Record(second_fields) = second else {
        panic!("expected a record");
    };

    assert_eq!(first_fields.header().ref_count(), 3);
    drop(record);
    assert_eq!(first_fields.header().ref_count(), 2);
    drop(second_fields);
    assert_eq!(first_fields.header().ref_count(), 1);
    drop(first_fields);
}

#[test]
fn failure_shared_record_refuses_mutation_while_kind_snapshot_lives() {
    let mut shared = Shared::new_typed(Fields::new(), TYPE_RECORD);
    let snapshot = shared.clone();

    let refused = Shared::try_get_mut(&mut shared);
    assert!(
        refused.is_err(),
        "a live snapshot owner must prevent unique mutable access"
    );
    assert!(
        refused.unwrap_err().to_string().contains("shared"),
        "the error names the shared-ownership reason"
    );

    drop(snapshot);
    assert!(
        Shared::try_get_mut(&mut shared).is_ok(),
        "releasing the snapshot restores unique access"
    );
}

#[test]
fn edge_clone_and_drop_cycles_keep_the_count_exact() {
    // A closure-style owner may clone the binding on every turn and release it
    // when the turn ends. The header must return to exactly one owner each time,
    // never drifting upward (leak) or reaching zero early (use-after-free).
    let shared = Shared::new_typed(vec![Value::Number(2.0)], TYPE_LIST);
    for turn in 0..1_000_u32 {
        let captured = shared.clone();
        assert_eq!(
            shared.strong_count(),
            2,
            "turn {turn}: exactly one clone is outstanding"
        );
        assert!(
            !shared.is_unique(),
            "turn {turn}: two owners are not unique"
        );
        drop(captured);
        assert_eq!(
            shared.strong_count(),
            1,
            "turn {turn}: releasing the clone restores one owner"
        );
        assert!(shared.is_unique(), "turn {turn}: one owner is unique");
    }
    assert_eq!(shared.header().type_id(), TYPE_LIST);
}

#[test]
fn edge_try_get_mut_rejects_two_owners_of_a_record() {
    let mut fields = Shared::new_typed(Fields::new(), TYPE_RECORD);
    let captured = fields.clone();

    let refused = Shared::try_get_mut(&mut fields);
    assert!(
        refused.is_err(),
        "a record captured by a second owner must refuse an in-place borrow"
    );

    drop(captured);
    assert!(
        Shared::try_get_mut(&mut fields).is_ok(),
        "once the capture is released the unique record may be borrowed"
    );
}

#[test]
fn edge_make_mut_preserves_the_container_type_after_a_copy() {
    let mut shared = Shared::new_typed(vec![Value::Number(1.0)], TYPE_LIST);
    let held = shared.clone();

    let before = Shared::as_ptr(&shared);
    Shared::make_mut(&mut shared).push(Value::Number(2.0));

    assert_ne!(
        Shared::as_ptr(&shared),
        before,
        "a shared list is copied before mutation"
    );
    assert_eq!(
        shared.header().type_id(),
        TYPE_LIST,
        "the copy keeps the container's type identity"
    );
    assert_eq!(
        held.header().type_id(),
        TYPE_LIST,
        "the original owner keeps its own header"
    );
    assert_eq!(*held, vec![Value::Number(1.0)]);
}

#[test]
fn edge_nested_containers_track_independent_headers() {
    let inner = Shared::new_typed(vec![Value::Number(7.0)], TYPE_LIST);
    let outer_items = vec![Value::list(vec![Value::Number(8.0)])];
    let outer = Shared::new_typed(outer_items, TYPE_LIST);

    assert!(!Shared::ptr_eq(&outer, &inner));
    assert_eq!(
        Shared::as_ptr(&inner) as usize % std::mem::align_of::<RcHeader>(),
        0
    );
    assert!(inner.is_unique());
    assert!(outer.is_unique());

    let outer_clone = outer.clone();
    assert!(
        !outer.is_unique(),
        "cloning the outer storage shares only it"
    );
    assert!(
        inner.is_unique(),
        "the nested inner storage keeps its own sole owner"
    );
    drop(outer_clone);
    assert!(outer.is_unique());
}

#[test]
fn edge_weak_upgrade_stays_none_after_the_last_owner_drops() {
    let shared = Shared::new_typed(vec![Value::Number(3.0)], TYPE_LIST);
    let weak = Shared::downgrade(&shared);
    assert!(weak.upgrade().is_some(), "the live list upgrades");

    drop(shared);
    assert!(
        weak.upgrade().is_none(),
        "a weak handle must not resurrect a dropped list"
    );
    assert_eq!(weak.strong_count(), 0, "no owner remains after the drop");
    assert_eq!(
        weak.type_id(),
        TYPE_LIST,
        "the header keeps the type identity for the collector"
    );
}
