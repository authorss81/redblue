//! Shared record shapes (V8-style hidden classes).
//!
//! A record's layout is an interned, immutable [`ShapeId`]. Records built with
//! the same field names in the same insertion order must share one descriptor;
//! a different order is a different layout; adding a field transitions to a new
//! shape and overwriting a value never does. These tests pin the sharing, the
//! transitions and the offsets the bytecode inline cache relies on.

use std::collections::BTreeSet;

use redblue::shape::{self, ShapeId};
use redblue::{Fields, Value, ValueKind};

/// A field map of `(name, number)` pairs, inserted left to right.
fn fields(pairs: &[(&str, f64)]) -> Fields {
    let mut map = Fields::new();
    for (name, number) in pairs {
        map.insert((*name).to_string(), Value::Number(*number));
    }
    map
}

/// The shape of a record value.
#[track_caller]
fn record_shape(value: &Value) -> ShapeId {
    match value.kind() {
        ValueKind::Record(fields) => fields.shape_id(),
        other => panic!("expected a record, got {other:?}"),
    }
}

#[test]
fn test_matching_insertion_order_shares_one_shape() {
    let first = Value::record(fields(&[("name", 1.0), ("age", 2.0)]));
    let second = Value::record(fields(&[("name", 3.0), ("age", 4.0)]));

    assert_eq!(
        record_shape(&first),
        record_shape(&second),
        "records with the same keys in the same order must share one shape"
    );
    assert_eq!(
        record_shape(&first),
        shape::intern(&["name".to_string(), "age".to_string()]),
        "a record's shape must be the interned shape of its key sequence"
    );
    assert_eq!(shape::field_offset(record_shape(&first), "name"), Some(0));
    assert_eq!(shape::field_offset(record_shape(&first), "age"), Some(1));
    assert_eq!(
        shape::keys(record_shape(&first)),
        vec!["name".to_string(), "age".to_string()],
        "shape::keys must return the layout in insertion order"
    );
}

#[test]
fn edge_shape_splits_when_the_insertion_order_differs() {
    let forward = Value::record(fields(&[("name", 1.0), ("age", 2.0)]));
    let backward = Value::record(fields(&[("age", 2.0), ("name", 1.0)]));

    assert_ne!(
        record_shape(&forward),
        record_shape(&backward),
        "the same keys in a different order are a different layout"
    );
    assert_eq!(shape::field_offset(record_shape(&backward), "age"), Some(0));
    assert_eq!(
        shape::field_offset(record_shape(&backward), "name"),
        Some(1)
    );
}

#[test]
fn edge_dynamic_key_addition_transitions_without_stale_offsets() {
    let mut map = Fields::new();
    assert_eq!(map.shape_id(), ShapeId::EMPTY, "a new record is empty");

    map.insert("name".to_string(), Value::Number(1.0));
    let named = map.shape_id();
    assert_ne!(named, ShapeId::EMPTY, "adding a field changes the shape");
    assert_eq!(shape::field_offset(named, "name"), Some(0));

    map.insert("age".to_string(), Value::Number(2.0));
    let named_and_aged = map.shape_id();
    assert_eq!(
        named_and_aged,
        shape::transition(named, "age"),
        "adding age must follow the transition table from the named shape"
    );
    assert_eq!(shape::field_offset(named_and_aged, "name"), Some(0));
    assert_eq!(shape::field_offset(named_and_aged, "age"), Some(1));

    // Overwriting an existing field is a value change, not a layout change.
    map.insert("name".to_string(), Value::Number(9.0));
    assert_eq!(
        map.shape_id(),
        named_and_aged,
        "overwriting a field must keep the shape and its offsets"
    );
    assert_eq!(map.get("name"), Some(&Value::Number(9.0)));
    assert_eq!(shape::field_offset(map.shape_id(), "name"), Some(0));
}

#[test]
fn edge_set_field_transitions_and_keeps_existing_offsets() {
    let mut record = Value::record(fields(&[("name", 1.0)]));
    let named = record_shape(&record);

    assert!(record.set_field("age", Value::Number(2.0)));
    let grown = record_shape(&record);
    assert_ne!(grown, named, "a new field must produce a new shape");
    assert_eq!(shape::field_offset(grown, "name"), Some(0));
    assert_eq!(shape::field_offset(grown, "age"), Some(1));

    assert!(record.set_field("name", Value::Number(7.0)));
    assert_eq!(
        record_shape(&record),
        grown,
        "overwriting through set_field must not split the shape"
    );
}

#[test]
fn edge_ten_thousand_records_share_one_shape() {
    let mut records = Vec::with_capacity(10_000);
    for index in 0..10_000 {
        records.push(Value::record(fields(&[("id", index as f64), ("ok", 1.0)])));
    }
    let list = Value::list(records);

    let ValueKind::List(items) = list.kind() else {
        panic!("Value::list must produce a list");
    };
    assert_eq!(items.len(), 10_000);
    let mut shapes = BTreeSet::new();
    for item in items.iter() {
        shapes.insert(record_shape(item));
    }
    assert_eq!(
        shapes.len(),
        1,
        "10,000 homogeneous records must share exactly one shape, got {shapes:?}"
    );
    assert_eq!(shape::len(*shapes.first().unwrap()), 2);
}

#[test]
fn edge_duplicate_key_overwrite_keeps_the_shape_and_the_last_value() {
    let duplicate = Fields::from([
        ("x".to_string(), Value::Number(1.0)),
        ("x".to_string(), Value::Number(2.0)),
    ]);

    assert_eq!(duplicate.len(), 1, "a repeated key collapses to one field");
    assert_eq!(
        duplicate.get("x"),
        Some(&Value::Number(2.0)),
        "a repeated key takes its last value"
    );
    assert_eq!(
        duplicate.shape_id(),
        shape::intern(&["x".to_string()]),
        "a repeated key must not leave a stale second offset in the shape"
    );
    assert_eq!(shape::field_offset(duplicate.shape_id(), "x"), Some(0));
}

#[test]
fn edge_missing_field_reads_nothing_and_has_no_offset() {
    let shape = shape::intern(&["name".to_string()]);
    assert_eq!(
        shape::field_offset(shape, "age"),
        None,
        "a field the shape does not have has no offset"
    );

    let value = redblue::run_source_value("set user to {name: \"Alice\"}\nuser.age")
        .expect("reading a missing field is documented to answer nothing");
    assert_eq!(
        value,
        Value::Nothing(),
        "a missing field must not invent a value"
    );
}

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

#[test]
fn edge_grown_record_still_reports_list_failure_cleanly() {
    let mut record = Value::record(fields(&[("name", 1.0)]));
    let original = record_shape(&record);
    assert!(record.set_field("age", Value::Number(2.0)));
    let grown = record_shape(&record);
    assert_ne!(original, grown, "a new field must change the shape");
    assert_eq!(shape::field_offset(original, "age"), None);
    assert_eq!(shape::field_offset(grown, "age"), Some(1));

    let result =
        redblue::run_source_value("set r to {name: 1}\nset r.age to 2\nset r.name to 3\nlength(r)");
    assert!(
        result.is_err(),
        "a record grown through set_field is still not a list, got {result:?}"
    );
    let error = result.unwrap_err();
    assert!(
        matches!(error, redblue::Error::Runtime(_, _)),
        "the failure must stay a clean runtime error, got {error:?}"
    );
    let message = error.to_string();
    assert!(
        message.contains("list"),
        "the failure must say a list is required, got {message:?}"
    );
}

#[test]
fn edge_field_write_on_a_non_record_is_rejected() {
    let mut value = Value::Number(5.0);

    assert!(
        !value.set_field("name", Value::Number(1.0)),
        "a number has no shape, so a field write must be refused rather than lost"
    );
    assert_eq!(value, Value::Number(5.0), "the number must be unchanged");
}

#[test]
fn edge_shaped_record_is_still_not_a_list() {
    let result = redblue::run_source_value("length({a: 1})");

    assert!(
        result.is_err(),
        "a shaped record is still not a list, got {result:?}"
    );
    let message = result.unwrap_err().to_string();
    assert!(
        message.contains("list"),
        "the failure must say a list is required, got {message:?}"
    );
}
