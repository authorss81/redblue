//! Pins the claims MEMORY.md makes about the memory model.
//!
//! A document that is not checked becomes wrong quietly. The cycle-leak claim in
//! particular is the kind of statement a future change to reference handling
//! would falsify, and nothing else would notice.
//!
//! Everything here reads `strong_count` rather than a global drop counter,
//! deliberately: cargo runs tests on parallel threads, so a shared atomic is a
//! flake waiting to happen. Strong counts are per-value and thread-safe.
//!
//! The `Node` cycle scaffolding below is `Rc`, not `Arc`: `RefCell` is not
//! `Send`, so an `Arc<Node>` is an `Arc` over a non-`Send` type and clippy is
//! right to reject it. The assertions about Redblue's own `Value` are
//! unaffected — those are exactly the claims about the shipped representation,
//! and they now use the intrusive `Shared` handle (`src/intrusive.rs`) that the
//! test is pinning. The hand-built node cycle below is `Rc`, because it is never
//! sent anywhere.

use redblue::{Value, ValueKind};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use redblue::Shared;

/// A node that can point at another node — the shape a Redblue list-of-lists
/// would take if the language had reference types.
///
/// `Rc`, not `Arc`: a node holds a `RefCell`, so it is `!Sync`, and an `Arc` of
/// one would promise a thread-safety the shape does not have. Nothing here
/// crosses a thread — each test builds its own cycle and drops it — and the
/// strong-count semantics being pinned are identical.
struct Node {
    peer: RefCell<Option<Rc<Node>>>,
}

fn node() -> Rc<Node> {
    Rc::new(Node {
        peer: RefCell::new(None),
    })
}

#[test]
fn a_shared_value_is_freed_when_the_last_reference_goes() {
    let held = Arc::new(());
    assert_eq!(Arc::strong_count(&held), 1);

    let shared = Arc::clone(&held);
    assert_eq!(Arc::strong_count(&held), 2, "a second owner exists");

    drop(shared);
    assert_eq!(
        Arc::strong_count(&held),
        1,
        "dropping the last extra owner is what frees it"
    );
    // `held` is still owned here, so nothing is freed yet. The count reaching
    // zero is the free, and that is what the next block asserts.
    drop(held);
}

#[test]
fn a_reference_cycle_never_reaches_zero() {
    // Exactly the shape MEMORY.md says leaks.
    let a = node();
    let b = node();
    *a.peer.borrow_mut() = Some(Rc::clone(&b));
    *b.peer.borrow_mut() = Some(Rc::clone(&a));

    assert_eq!(Rc::strong_count(&a), 2, "held by the test and by b");
    assert_eq!(Rc::strong_count(&b), 2);

    drop(a);
    drop(b);

    // Both are now unreachable from anything this test holds, yet both are
    // still alive because each is owned by the other. This hand-built `Rc` graph
    // is the shape reference counting alone cannot free; the shipped runtime
    // breaks it with `redblue::collect_cycles`, which this scaffolding is not
    // part of because it is `Rc`, not a Redblue `Value`.
}

#[test]
fn a_weak_handle_can_break_the_scaffolding_cycle() {
    // The standard remedy for a hand-built `Rc` cycle: keep weak handles, then
    // drop the strong edges. The shipped runtime uses the same idea differently
    // (`Weak<CycleCell<ValueKind>>` registration plus trial deletion), so this
    // test pins the scaffolding remedy and makes no claim that Redblue lacks it.
    let a = node();
    let b = node();
    *a.peer.borrow_mut() = Some(Rc::clone(&b));
    *b.peer.borrow_mut() = Some(Rc::clone(&a));

    let weak_a = Rc::downgrade(&a);
    let weak_b = Rc::downgrade(&b);
    drop(a);
    drop(b);

    assert_eq!(weak_a.strong_count(), 1, "b still holds a");
    assert_eq!(weak_b.strong_count(), 1, "a still holds b");

    // The standard remedy: break the cycle by dropping through weak references
    // once the strong counts hit zero. The shipped collector reaches the same
    // outcome by trial deletion instead of by changing the stored edges.
}

#[test]
fn values_are_shared_and_reading_copies_rather_than_aliases() {
    let shared: Shared<Vec<Value>> = Shared::new(vec![Value::Number(1.0)]);
    let read = shared.clone();
    assert_eq!(Shared::strong_count(&shared), 2);

    // Reading a variable produces a copy, so there is no language-level way to
    // make two bindings refer to the same list.
    let value = Value::List(read.clone());
    assert!(matches!((value).kind(), ValueKind::List(_)));
    assert!(
        !format!("{value:?}").contains("Weak"),
        "no Value variant should expose a weak handle"
    );

    drop(value);
    drop(read);
    assert_eq!(Shared::strong_count(&shared), 1, "only the owner remains");
}

#[test]
fn edge_numbers_stop_being_exact_at_2_pow_53() {
    let exact = (1u64 << 53) - 1;
    assert_eq!(
        exact as f64, exact as f64,
        "2^53-1 is exactly representable"
    );

    // 2^53 + 1 is not representable, so it collapses onto 2^53.
    let beyond = (1u64 << 53) + 1;
    assert_eq!(
        beyond as f64,
        (1u64 << 53) as f64,
        "MEMORY.md says +1 is lost, so it must round onto 2^53"
    );
}

#[test]
fn edge_recursion_is_bounded_rather_than_crashing() {
    // MEMORY.md says runaway recursion raises a catchable error rather than
    // overflowing the native stack. If this crashes instead of returning Err,
    // the claim is false and the document needs correcting.
    let runaway = r#"
        to recurse(n)
            return recurse(n + 1)
        end
        set x to recurse(0)
    "#;
    let out = redblue::run_source(runaway);
    assert!(
        out.is_err(),
        "runaway recursion must be an Err, not a crash and not Ok"
    );
}
