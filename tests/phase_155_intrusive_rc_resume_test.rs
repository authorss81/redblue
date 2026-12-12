//! Phase 155 resume — intrusive header behaviour beyond the first suite.
//!
//! The first suite pins the layout and the basic transitions. These tests pin
//! the transitions a reuse pass actually depends on: copy-on-write in the
//! presence of a closure-style second owner, the weak-handle refusal channel,
//! metadata that must not perturb uniqueness, and the header that outlives the
//! payload for a weak handle.

use redblue::intrusive::{Shared, SharedWeak, TYPE_LIST, TYPE_RECORD};

#[test]
fn edge_make_mut_copies_when_a_closure_style_owner_captured_the_list() {
    let mut binding = Shared::new_typed(vec![1_u32], TYPE_LIST);
    let captured = binding.clone();
    let original_address = Shared::as_ptr(&binding);

    let data = Shared::make_mut(&mut binding);
    data.push(2);

    assert_ne!(
        Shared::as_ptr(&binding),
        original_address,
        "a second owner must force make_mut to copy rather than alias"
    );
    assert_eq!(&*binding, &vec![1, 2], "the binding sees its own mutation");
    assert_eq!(
        &*captured,
        &vec![1],
        "the captured copy must not observe the binding's mutation"
    );
    assert!(binding.is_unique(), "the fresh copy has one owner");
    assert!(captured.is_unique(), "the captured copy has one owner");
    assert_eq!(captured.strong_count(), 1);
}

#[test]
fn edge_try_get_mut_refuses_while_a_weak_handle_is_live() {
    let mut shared = Shared::new_typed(5_u32, TYPE_RECORD);
    let weak = Shared::downgrade(&shared);

    assert_eq!(
        shared.strong_count(),
        1,
        "the weak handle does not count as an owner"
    );
    assert!(
        Shared::try_get_mut(&mut shared).is_err(),
        "an upgradeable weak handle must refuse the mutable borrow, not alias"
    );

    drop(weak);
    assert!(
        Shared::try_get_mut(&mut shared).is_ok(),
        "dropping the last weak handle restores the mutable borrow"
    );
}

#[test]
fn edge_flags_and_mark_round_trip_without_changing_uniqueness() {
    let shared = Shared::new_typed(0_u8, TYPE_LIST);
    let header = Shared::header(&shared);

    header.set_flag(7, true);
    header.set_mark(0xab);

    assert!(header.has_flag(7), "the engine flag bit is stored");
    assert_eq!(header.mark(), 0xab, "the collector mark byte is stored");
    assert_eq!(
        header.ref_count(),
        1,
        "metadata writes never touch the reference count"
    );
    assert!(
        shared.is_unique(),
        "a flagged, marked allocation is still uniquely owned"
    );

    let sibling = shared.clone();
    assert_eq!(
        Shared::header(&sibling).flags(),
        header.flags(),
        "the metadata lives in the shared header, not per handle"
    );
    assert!(!shared.is_unique(), "the clone still makes it shared");
}

#[test]
fn edge_a_weak_handle_reports_the_container_type_after_the_owner_drops() {
    let shared = Shared::new_typed(vec![1_u32], TYPE_LIST);
    let weak: SharedWeak<Vec<u32>> = Shared::downgrade(&shared);

    drop(shared);

    assert_eq!(
        weak.type_id(),
        TYPE_LIST,
        "the header outlives the payload for the weak handle"
    );
    assert_eq!(weak.strong_count(), 0, "no owner remains");
    assert!(
        weak.upgrade().is_none(),
        "a dead allocation must not be resurrected"
    );
}

#[test]
fn edge_an_empty_shared_list_is_unique_and_mutable() {
    let mut shared: Shared<Vec<u32>> = Shared::new_typed(Vec::new(), TYPE_LIST);

    assert!(shared.is_empty(), "the empty payload is preserved");
    assert!(shared.is_unique(), "an empty allocation is still unique");
    assert_eq!(Shared::header(&shared).type_id(), TYPE_LIST);

    let borrow = Shared::get_mut(&mut shared).expect("an empty unique list is mutable");
    borrow.push(9);

    assert_eq!(&*shared, &vec![9], "the in-place write landed");
    assert_eq!(Shared::header(&shared).ref_count(), 1);
}

#[test]
fn edge_records_and_lists_do_not_share_a_header() {
    let record = Shared::new_typed(redblue::Fields::new(), TYPE_RECORD);
    let list = Shared::new_typed(Vec::<u32>::new(), TYPE_LIST);

    assert_ne!(
        Shared::as_ptr(&record) as usize,
        Shared::as_ptr(&list) as usize,
        "two live allocations have distinct payload addresses"
    );
    assert_eq!(record.header().type_id(), TYPE_RECORD);
    assert_eq!(list.header().type_id(), TYPE_LIST);
    assert_eq!(
        record.header().ref_count(),
        1,
        "the record header is independent of the list header"
    );
    assert_eq!(list.header().ref_count(), 1);
}
