use std::mem::size_of;

use redblue::Fields;
use redblue::{run_source_value, FunctionBody, FunctionValue, Value};

/// The finding is that a `Value` was wider than sixteen bytes. It is sixteen
/// now: one machine word of payload and the discriminant, because every variant
/// that used to carry more than a word now carries a pointer instead.
#[test]
fn edge_value_is_at_most_sixteen_bytes() {
    assert!(
        size_of::<Value>() <= 16,
        "Value was {} bytes; the phase-149 contract caps it at 16",
        size_of::<Value>()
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
    let object = Value::object("Greeter".to_string(), fields);
    assert_eq!(object.type_name(), "object");
    assert_eq!(object.to_string(), "<object>");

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
        error.to_string().contains("number") || error.to_string().contains("text"),
        "the kind error should name the kinds, got: {error}"
    );
}

/// A quiet guard against a later change that reintroduces a wide payload
/// without noticing: the function payload must live behind the enum, not
/// inside it.
#[test]
fn edge_function_value_stays_a_pointer_in_the_enum() {
    assert!(
        size_of::<Value>() < size_of::<FunctionValue>(),
        "the function payload must live behind the enum, not inside it"
    );
}
