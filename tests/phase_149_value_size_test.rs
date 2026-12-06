use std::mem::size_of;

use redblue::Fields;
use redblue::{run_source_value, FunctionBody, FunctionValue, Span, Value, ValueKind};

/// The phase-149 acceptance is eight bytes: one machine word, with every
/// payload behind the handle whether it is a number, a text, a list or an
/// object.
///
/// The equality is deliberate. An upper bound of sixteen would pass a layout
/// that still carried a discriminant beside the pointer, which is exactly the
/// regression this test exists to catch.
#[test]
fn edge_value_is_one_machine_word() {
    assert_eq!(
        size_of::<Value>(),
        8,
        "a Value must be one 64-bit machine word, with every payload behind the handle"
    );
}

/// The large payloads were moved behind a pointer, not dropped. Each one still
/// carries the same value and still compares, prints and reports its kind the
/// same way.
#[test]
fn edge_indirected_payloads_keep_their_value() {
    let text = Value::Text(Box::new("hello".to_string()));
    assert_eq!(text, Value::Text(Box::new("hello".to_string())));
    assert_eq!(text.type_name(), "text");
    assert!(text.is_truthy());

    let mut fields = Fields::new();
    fields.insert("name".to_string(), text.clone());
    let object = Value::object("Greeter".to_string(), fields.clone());
    assert_eq!(object, Value::object("Greeter".to_string(), fields));
    assert_eq!(object.type_name(), "object");
    assert_eq!(object.to_string(), "<object>");
    match object.kind() {
        ValueKind::Object(object) => assert_eq!(object.fields.get("name"), Some(&text)),
        other => panic!("an object built by Value::object must stay an object, got {other}"),
    }

    let function = Value::Function(Box::new(FunctionValue::new(
        "greet".to_string(),
        Vec::new(),
        FunctionBody::Statements(std::sync::Arc::new(Vec::new())),
        std::sync::Arc::new(Vec::new()),
    )));
    assert_eq!(function.type_name(), "function");
    assert_eq!(function.to_string(), "<function greet>");

    let date = Value::Date(Box::new(
        chrono::NaiveDateTime::parse_from_str("2024-01-02 03:04:05", "%Y-%m-%d %H:%M:%S").unwrap(),
    ));
    assert_eq!(date.type_name(), "date");
    assert!(date.to_string().contains("2024"));

    let duration = Value::Duration(Box::new(chrono::TimeDelta::days(2)));
    assert_eq!(duration.type_name(), "duration");
    assert!(duration.to_string().contains('2'));

    let decimal = Value::Decimal(Box::new(
        redblue::decimal::Decimal::parse("1.25").expect("1.25 is an exact decimal"),
    ));
    assert_eq!(decimal.type_name(), "decimal");
    assert_eq!(decimal.to_string(), "1.25");
}

/// A `Value` still cannot be confused across kinds just because the kinds are
/// stored behind a pointer: equality stays kind-sensitive, and the failure the
/// language reports for a wrong kind still fires.
#[test]
fn failure_wrong_kind_is_still_refused() {
    assert_ne!(Value::Number(3.0), Value::Text(Box::new("3".to_string())));
    assert_ne!(Value::Text(Box::new("3".to_string())), Value::Number(3.0));

    let error = run_source_value("1 + \"two\"").expect_err("text is not a number");
    assert!(
        error.to_string().contains("Cannot add non-numbers"),
        "the addition kind error must name the operation, got: {error}"
    );
}

/// A quiet guard against a later change that reintroduces a wide payload
/// without noticing: the function and text payloads must live behind a pointer,
/// not inside the handle.
///
/// `Box<T>` is pointer-sized for every `T`, so asserting that would be a
/// tautology. These assertions instead compare the payload widths themselves:
/// each payload is wider than a machine word, which is why it has to be boxed.
/// The size check is the equality the phase accepts, not a regression bound.
#[test]
fn edge_function_value_stays_a_pointer_in_the_enum() {
    assert_eq!(size_of::<Value>(), 8, "Value must stay one machine word");
    assert!(
        size_of::<FunctionValue>() > size_of::<usize>(),
        "the function payload is wider than a pointer and so must be boxed"
    );
    assert!(
        size_of::<String>() > size_of::<usize>(),
        "text is wider than a pointer and so must be boxed"
    );
    assert!(
        size_of::<FunctionValue>() > size_of::<Value>(),
        "the function payload must live behind the enum, not inside it"
    );
}

/// Boxing the wide payloads must not change number identity: the two zeroes
/// compare equal (IEEE-754) while a NaN still differs from itself, and the
/// inline kinds keep their names.
#[test]
fn edge_boxed_layout_keeps_inline_number_semantics() {
    assert_eq!(Value::Number(0.0), Value::Number(-0.0));
    assert_ne!(Value::Number(f64::NAN), Value::Number(f64::NAN));
    assert_eq!(Value::Number(1.0).type_name(), "number");
    assert_eq!(Value::YesNo(true).type_name(), "yes/no");
    assert_eq!(Value::Nothing().type_name(), "nothing");
}

/// A boxed list is still copy-on-write: appending through one binding must not
/// reach a clone that shares the old storage through its `Arc`.
#[test]
fn edge_cloned_list_append_does_not_reach_the_original() {
    let mut grown = Value::list(vec![Value::Number(1.0)]);
    let original = grown.clone();

    assert!(grown.append(Value::Number(2.0)));
    assert_eq!(
        grown,
        Value::list(vec![Value::Number(1.0), Value::Number(2.0)])
    );
    assert_eq!(original, Value::list(vec![Value::Number(1.0)]));
}

/// The record write path uses `get_var(...).kind()` and `Arc::make_mut` on the
/// field map, which is a different branch from `Value::append`. A write through
/// a cloned record must still leave the original binding's fields untouched, so
/// the outer handle cannot alias two records into one shared write.
#[test]
fn edge_cloned_record_field_write_does_not_reach_the_original() {
    let result = run_source_value(
        "set original to {x: 1}\nset copy to original\nset copy.x to 2\n[original.x, copy.x]",
    )
    .expect("a record field write should run");
    assert_eq!(
        result,
        Value::list(vec![Value::Number(1.0), Value::Number(2.0)]),
        "setting a field on a cloned record must not mutate the original"
    );
}

/// A declared object's field write follows the same copy-on-write route as a
/// record, so an instance produced from a clone keeps its own field value.
#[test]
fn edge_cloned_object_field_write_does_not_reach_the_original() {
    let result = run_source_value(
        "object Counter\n    has total default 0\nend\n\
         set original to Counter\nset copy to original\nset copy.total to 3\n\
         [original.total, copy.total]",
    )
    .expect("an object field write should run");
    assert_eq!(
        result,
        Value::list(vec![Value::Number(0.0), Value::Number(3.0)]),
        "setting a field on a cloned object must not mutate the original"
    );
}

/// The boxed representation must still route a wrong-kind operation through the
/// language's clean error path rather than a panic or a silent answer.
#[test]
fn failure_text_arithmetic_is_still_refused() {
    let error = run_source_value("1 - \"two\"").expect_err("text is not a number");
    assert!(
        error.to_string().contains("Cannot subtract non-numbers"),
        "the subtraction kind error must name the operation, got: {error}"
    );
}

/// The float payload is behind a pointer, but not across a lossy conversion:
/// the boundaries that break a naive int/float packing keep their exact bits.
#[test]
fn edge_numeric_boundaries_survive_the_handle() {
    let exact = (1u64 << 53) as f64;
    for number in [
        f64::INFINITY,
        f64::NEG_INFINITY,
        -0.0,
        f64::MIN,
        f64::MAX,
        exact,
        exact + 1.0,
        -2147483648.0,
    ] {
        let value = Value::Number(number);
        match value.into_kind() {
            ValueKind::Number(round) => assert_eq!(
                round.to_bits(),
                number.to_bits(),
                "{number} must survive the one-word handle bit for bit"
            ),
            other => panic!("a number must stay a number, got {other:?}"),
        }
    }
    assert_eq!(Value::Number(0.0), Value::Number(-0.0));
    assert_ne!(Value::Number(exact), Value::Number(exact + 2.0));
    assert_eq!(Value::Number(exact), Value::Number(exact + 1.0));
    assert_ne!(Value::Number(f64::NAN), Value::Number(f64::NAN));
}

/// The raw variant constructor round-trips non-finite floats so the layout can
/// be tested at its boundaries, but `Value::number` is the guarded door a
/// computed number goes through and must still refuse them.
#[test]
fn failure_guarded_number_refuses_non_finite() {
    let at = Span::new(1, 1);
    for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let error = Value::number(number, at)
            .expect_err("Value::number must refuse a non-finite computed number");
        assert!(
            error.to_string().contains("is not a finite number"),
            "the refusal must name the finite-number rule, got: {error}"
        );
    }
    assert!(
        Value::number(1.0, at).is_ok(),
        "a finite computed number must still pass the guarded door"
    );
}

/// Text behind the handle keeps every byte sequence the language accepts,
/// including the empty string, escapes, emoji, CJK, RTL and combining marks.
#[test]
fn edge_unicode_and_empty_text_survive_the_handle() {
    for text in [
        "",
        "\"",
        "\\",
        "line\nbreak",
        "emoji 😀",
        "日本語",
        "مرحبا",
        "e\u{301}",
    ] {
        let value = Value::Text(Box::new(text.to_string()));
        assert_eq!(value.type_name(), "text");
        assert_eq!(value.to_string(), text);
        assert_eq!(value, Value::Text(Box::new(text.to_string())));
        match value.into_kind() {
            ValueKind::Text(round) => assert_eq!(round.as_str(), text),
            other => panic!("text must stay text, got {other:?}"),
        }
    }
}

/// Nesting is not flattened by the handle: a list inside a record inside a
/// list still compares structurally, and an empty list stays empty.
#[test]
fn edge_nested_lists_and_records_compare_structurally() {
    let empty = Value::list(Vec::new());
    assert_eq!(empty, Value::list(Vec::new()));
    assert_eq!(empty.to_string(), "[]");

    let mut fields = Fields::new();
    fields.insert("items".to_string(), Value::list(vec![Value::Number(1.0)]));
    let record = Value::record(fields);

    let nested = Value::list(vec![record.clone(), Value::list(vec![Value::Nothing()])]);
    let same = Value::list(vec![record, Value::list(vec![Value::Nothing()])]);
    assert_eq!(nested, same, "a clone must compare equal to its source");
}

/// An out-of-bounds index is still a clean runtime error, not a panic that the
/// one-word handle hides.
#[test]
fn failure_out_of_bounds_index_is_a_clean_runtime_error() {
    let error = run_source_value("set xs to [1, 2]\nxs[999]")
        .expect_err("index 999 of a two-element list must be refused");
    assert!(
        error.to_string().contains("out of bounds"),
        "the refusal must name the bound, got: {error}"
    );
}
