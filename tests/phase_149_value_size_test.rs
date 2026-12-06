use std::mem::size_of;

use redblue::Fields;
use redblue::{run_source_value, FunctionBody, FunctionValue, Value, ValueKind};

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
