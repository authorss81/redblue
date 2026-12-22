//! Shared record shapes (V8-style hidden classes).
//!
//! A record's layout is an interned, immutable [`ShapeId`]. Records built with
//! the same field names in the same insertion order must share one descriptor;
//! a different order is a different layout; adding a field transitions to a new
//! shape and overwriting a value never does. These tests pin the sharing, the
//! transitions and the offsets the bytecode inline cache relies on.

use std::collections::BTreeSet;

use redblue::bytecode::vm::BytecodeVm;
use redblue::shape::{self, ShapeId};
use redblue::{compile_source, Fields, Value, ValueKind};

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

/// Compiles and runs `source` on the bytecode VM, returning it for cache counts.
#[track_caller]
fn run_bytecode(source: &str) -> BytecodeVm {
    let chunk = compile_source(source)
        .unwrap_or_else(|error| panic!("source must compile: {error}\n{source}"));
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    vm.run(&chunk)
        .unwrap_or_else(|error| panic!("source must run: {error}\n{source}"));
    vm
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

    // Field-map insertion advances the cached shape one transition at a time
    // and leaves every earlier offset intact. If `Fields::insert` stopped
    // maintaining the cached shape, this layout lookup would disagree.
    let mut map = Fields::new();
    map.insert("name".to_string(), Value::Number(1.0));
    map.insert("age".to_string(), Value::Number(2.0));
    let shape = map.shape_id();
    assert_eq!(
        shape,
        shape::intern(&["name".to_string(), "age".to_string()]),
        "insert-built and intern-built layouts must share one id"
    );
    assert_eq!(shape::field_offset(shape, "name"), Some(0));
    assert_eq!(shape::field_offset(shape, "age"), Some(1));
    assert_eq!(
        shape::keys(shape),
        vec!["name".to_string(), "age".to_string()]
    );

    // A record grown through `set_field` keeps its shape-cached reads correct
    // through the bytecode LOAD_PROPERTY path.
    let read = redblue::run_source_value(
        "set r to {a: 1}\nset r.b to 2\nset r.c to 3\nr.a * 100 + r.b * 10 + r.c",
    )
    .expect("reading fields of a grown record must succeed");
    assert_eq!(read, Value::Number(123.0));
}

#[test]
fn edge_shaped_record_is_still_not_a_list() {
    let shaped = Value::record(fields(&[("a", 1.0), ("b", 2.0)]));
    let shape = record_shape(&shaped);
    assert_ne!(
        shape,
        ShapeId::EMPTY,
        "a populated record must carry an interned shape"
    );
    assert_eq!(shape::field_offset(shape, "a"), Some(0));
    assert_eq!(shape::field_offset(shape, "b"), Some(1));
    assert_eq!(shape::keys(shape), vec!["a".to_string(), "b".to_string()]);
    assert_eq!(shape::len(shape), 2);

    let result = redblue::run_source_value("set r to {a: 1}\nset r.b to 2\nlength(r)");

    assert!(
        result.is_err(),
        "a shaped record is still not a list, got {result:?}"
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
fn edge_overflow_shape_degrades_without_poisoning_the_registry() {
    assert_eq!(shape::field_offset(ShapeId::OVERFLOW, "name"), None);
    assert_eq!(shape::keys(ShapeId::OVERFLOW), Vec::<String>::new());
    assert_eq!(shape::len(ShapeId::OVERFLOW), 0);
    assert_eq!(
        shape::transition(ShapeId::OVERFLOW, "name"),
        ShapeId::OVERFLOW,
        "an overflow record must stay overflow instead of allocating a new shape"
    );

    let healthy = shape::intern(&["still_interned".to_string()]);
    assert_eq!(
        shape::field_offset(healthy, "still_interned"),
        Some(0),
        "an overflow marker must not poison later interning"
    );
}

#[test]
fn edge_property_cache_hits_across_records_sharing_one_shape() {
    let mut vm = run_bytecode(
        "to read_x(r)\n\
             give back r.x\n\
         end\n\
         set records to [{x: 1, y: 2}, {x: 3, y: 4}, {x: 5, y: 6}, {x: 7, y: 8}, {x: 9, y: 10}, {x: 11, y: 12}]\n\
         set total to 0\n\
         repeat 20 times\n\
             for each record in records\n\
                 set total to total + read_x(record)\n\
             end\n\
         end\n\
         say total\n",
    );

    assert_eq!(vm.take_output(), vec!["720".to_string()]);
    assert!(
        vm.inline_cache_hits() >= 119,
        "one r.x site reading six distinct records with the same shape must hit after the first miss: hits={} misses={}",
        vm.inline_cache_hits(),
        vm.inline_cache_misses()
    );
    assert!(
        vm.inline_cache_misses() >= 1,
        "the first read of the shared shape must still be a miss: hits={} misses={}",
        vm.inline_cache_hits(),
        vm.inline_cache_misses()
    );
}

#[test]
fn edge_property_cache_follows_a_grown_record() {
    let mut vm = run_bytecode(
        "to read_x(r)\n\
             give back r.x\n\
         end\n\
         set r to {x: 5}\n\
         set first to read_x(r)\n\
         set r.y to 2\n\
         set second to read_x(r)\n\
         set third to read_x(r)\n\
         say first * 100 + second * 10 + third\n",
    );

    assert_eq!(
        vm.take_output(),
        vec!["555".to_string()],
        "each read must see the value at the shape's current offset"
    );
    assert!(
        vm.inline_cache_misses() >= 2,
        "growing the record changes its shape and forces a miss/re-learn: hits={} misses={}",
        vm.inline_cache_hits(),
        vm.inline_cache_misses()
    );
    assert!(
        vm.inline_cache_hits() >= 1,
        "the read after re-learning the grown shape must hit: hits={} misses={}",
        vm.inline_cache_hits(),
        vm.inline_cache_misses()
    );
}

#[test]
fn edge_deref_mut_invalidates_the_cached_shape() {
    let mut map = fields(&[("first", 1.0), ("second", 2.0)]);
    let original = map.shape_id();
    assert_eq!(shape::field_offset(original, "second"), Some(1));

    let removed = map.shift_remove("first");
    assert_eq!(
        removed,
        Some(Value::Number(1.0)),
        "the DerefMut mutation must remove the field from the underlying map"
    );

    let updated = map.shape_id();
    assert_ne!(
        updated, original,
        "a mutation through DerefMut must invalidate the cached shape"
    );
    assert_eq!(
        shape::field_offset(updated, "first"),
        None,
        "a removed field must not keep a stale offset"
    );
    assert_eq!(
        shape::field_offset(updated, "second"),
        Some(0),
        "the surviving field must report its new offset"
    );
    assert_eq!(shape::keys(updated), vec!["second".to_string()]);
    assert_eq!(shape::len(updated), 1);
}
