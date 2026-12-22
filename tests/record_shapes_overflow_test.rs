//! Record-shape registry overflow bound.
//!
//! Deliberately kept in its own integration-test binary: the shape registry is
//! process-wide and this test saturates it to `MAX_SHAPES`, so it must not share
//! a process with tests that expect real offsets and lengths.

use redblue::shape::{self, ShapeId};
use redblue::{Fields, Value};

#[test]
fn edge_record_growth_keeps_the_shape_registry_bounded() {
    let mut map = Fields::new();
    for index in 0..20_000 {
        map.insert(format!("field_{index:05}"), Value::Number(index as f64));
    }

    assert_eq!(map.len(), 20_000, "the record itself must keep every field");
    assert_eq!(
        map.shape_id(),
        ShapeId::OVERFLOW,
        "past the registry cap a record must answer the overflow marker"
    );
    let stats = shape::registry_stats();
    assert!(
        stats.shapes <= shape::MAX_SHAPES,
        "retained shapes must stay capped: {} > {}",
        stats.shapes,
        shape::MAX_SHAPES
    );
    assert!(
        stats.key_bytes <= shape::MAX_SHAPES * 32,
        "retained key bytes must stay linear and capped: {}",
        stats.key_bytes
    );
}
