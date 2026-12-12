//! Phase 155 — intrusive reference headers, concurrency and layout edges.
//!
//! The header's counts are atomics, so uniqueness must stay exact when owners
//! are cloned on other threads, when the payload is zero-sized, and when two
//! allocations hold equal values but are not the same allocation.

use std::sync::{Arc, Barrier};

use redblue::intrusive::{Shared, TYPE_HOST, TYPE_LIST, TYPE_RECORD};

#[test]
fn edge_ref_count_stays_exact_across_threads_cloning_and_dropping() {
    let shared = Shared::new_typed(vec![1_u8, 2, 3], TYPE_LIST);
    let barrier = Arc::new(Barrier::new(3));
    let mut workers = Vec::new();

    for _ in 0..2 {
        let clone = Shared::clone(&shared);
        let gate = Arc::clone(&barrier);
        workers.push(std::thread::spawn(move || {
            gate.wait();
            assert!(
                !clone.is_unique(),
                "a clone on another thread must make the allocation shared"
            );
            drop(clone);
        }));
    }

    barrier.wait();
    for worker in workers {
        worker.join().expect("the cloning worker should not panic");
    }

    assert!(
        shared.is_unique(),
        "the count must return to exactly one after the clones drop"
    );
    assert_eq!(shared.strong_count(), 1);
    assert_eq!(*shared, vec![1, 2, 3], "the payload is untouched");
}

#[test]
fn edge_try_get_mut_fails_while_another_thread_owns_the_handle() {
    let mut shared = Shared::new_typed(vec![9_u8], TYPE_LIST);
    let barrier = Arc::new(Barrier::new(2));
    let held = Shared::clone(&shared);
    let gate = Arc::clone(&barrier);

    let worker = std::thread::spawn(move || {
        gate.wait();
        assert!(
            !held.is_unique(),
            "two owners must be visible on the worker"
        );
        held
    });

    barrier.wait();
    assert!(
        Shared::try_get_mut(&mut shared).is_err(),
        "a second owner on another thread must refuse the mutable borrow"
    );
    let released = worker.join().expect("the owner thread should not panic");
    drop(released);

    assert!(
        Shared::try_get_mut(&mut shared).is_ok(),
        "the borrow is granted again once the other owner drops"
    );
}

#[test]
fn edge_zero_sized_payload_still_tracks_uniqueness() {
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    struct Marker;

    let unique = Shared::new_typed(Marker, TYPE_HOST);
    assert!(unique.is_unique(), "a fresh zero-sized payload is unique");

    let shared = Shared::clone(&unique);
    assert!(!unique.is_unique(), "a clone makes even a ZST shared");
    assert_eq!(unique.header().type_id(), TYPE_HOST);

    drop(shared);
    assert!(unique.is_unique(), "dropping the clone restores uniqueness");
}

#[test]
fn edge_equal_values_in_separate_allocations_are_not_ptr_eq() {
    let left = Shared::new_typed(5_u32, TYPE_RECORD);
    let right = Shared::new_typed(5_u32, TYPE_RECORD);

    assert_eq!(left, right, "value equality compares payloads");
    assert!(
        !Shared::ptr_eq(&left, &right),
        "distinct allocations with equal values are not the same allocation"
    );

    let same = Shared::clone(&left);
    assert!(
        Shared::ptr_eq(&left, &same),
        "clones point at the same allocation"
    );
}
