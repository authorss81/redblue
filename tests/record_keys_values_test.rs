//! A record is Redblue's only map type, so it has to be enumerable.
//!
//! `keys(record)` answers its field names and `values(record)` its field values,
//! both in insertion order. Before these builtins a program could build a record
//! with `json.parse` but could neither count it nor read its fields back except
//! one at a time.

use indexmap::IndexMap;

use redblue::bytecode::compile_source;
use redblue::bytecode::vm::BytecodeVm;
use redblue::{Error, Value};

/// Lexes and parses `source`.
#[track_caller]
fn parse(source: &str) -> redblue::parser::Program {
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    redblue::parser::parse(tokens).expect("source should parse")
}

/// Runs `source` through the tree-walker and returns the value of its last
/// statement.
#[track_caller]
fn walk(source: &str) -> Value {
    let (_vm, result) = redblue::run_isolated(&parse(source));
    result.unwrap_or_else(|error| panic!("the walker refused {source:?}: {error}"))
}

/// Runs `source` through the bytecode VM and returns the value of its last
/// statement.
#[track_caller]
fn compiled(source: &str) -> Value {
    let chunk = compile_source(source).unwrap_or_else(|error| panic!("{source}: {error}"));
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    vm.run(&chunk)
        .unwrap_or_else(|error| panic!("the bytecode VM refused {source:?}: {error}"))
}

/// Runs `source` on both engines, asserts they agree, and returns the answer.
#[track_caller]
fn both(source: &str) -> Value {
    let walked = walk(source);
    let compiled = compiled(source);
    assert_eq!(
        walked, compiled,
        "the two engines disagree about {source:?}"
    );
    walked
}

/// Runs `source` and returns the error it produced.
#[track_caller]
fn eval_err(source: &str) -> Error {
    let (_vm, result) = redblue::run_isolated(&parse(source));
    result.expect_err("source should have failed")
}

/// Asserts `source` fails with a `Runtime` error whose message contains `part`.
#[track_caller]
fn assert_runtime_error(source: &str, part: &str) {
    match eval_err(source) {
        Error::Runtime(message, span) => {
            assert!(
                message.contains(part),
                "expected a message containing `{part}`, got `{message}`"
            );
            assert!(span.is_known(), "failed without a source span");
        }
        other => panic!("expected a Runtime error, got {other:?}"),
    }
}

fn texts(items: &[&str]) -> Value {
    Value::list(
        items
            .iter()
            .map(|item| Value::Text(Box::new((*item).to_string())))
            .collect(),
    )
}

fn numbers(items: &[f64]) -> Value {
    Value::list(items.iter().copied().map(Value::Number).collect())
}

fn record(pairs: &[(&str, Value)]) -> Value {
    let mut fields = IndexMap::new();
    for (key, value) in pairs {
        fields.insert((*key).to_string(), value.clone());
    }
    Value::record(fields)
}

#[test]
fn edge_keys_and_values_keep_insertion_order() {
    assert_eq!(both("keys({b: 2, a: 1})"), texts(&["b", "a"]));
    assert_eq!(both("values({b: 2, a: 1})"), numbers(&[2.0, 1.0]));
}

#[test]
fn edge_empty_and_singleton_records_answer_empty_and_one_element_lists() {
    assert_eq!(both("keys({})"), Value::list(vec![]));
    assert_eq!(both("values({})"), Value::list(vec![]));
    assert_eq!(both("keys({only: 7})"), texts(&["only"]));
    assert_eq!(both("values({only: 7})"), numbers(&[7.0]));
    assert_eq!(
        both("length(keys({a: 1, b: 2}))"),
        Value::Number(2.0),
        "keys answers a list, so length counts it"
    );
    assert_eq!(both("length(values({a: 1, b: 2}))"), Value::Number(2.0));
}

#[test]
fn edge_non_record_is_refused_by_name_and_offending_type() {
    assert_runtime_error("keys(5)", "keys");
    assert_runtime_error("keys(5)", "number");
    assert_runtime_error("values(\"x\")", "values");
    assert_runtime_error("values(\"x\")", "text");
    assert_runtime_error("keys([1, 2])", "keys");
    assert_runtime_error("keys([1, 2])", "list");
    assert_runtime_error("values(nothing)", "values");
    assert_runtime_error("values(nothing)", "nothing");
    assert_runtime_error("keys()", "keys");
    assert_runtime_error("values()", "values");
}

#[test]
fn edge_nested_record_values_and_keyword_like_field_names() {
    let nested = both("values({outer: {inner: 1}, other: 2})");
    assert_eq!(
        nested,
        Value::list(vec![
            record(&[("inner", Value::Number(1.0))]),
            Value::Number(2.0)
        ])
    );
    assert_eq!(
        both("keys(values({outer: {inner: 1}}) at 0)"),
        texts(&["inner"])
    );

    assert_eq!(
        both("keys(json.parse(\"{\\\"if\\\": 1, \\\"end\\\": 2}\"))"),
        texts(&["if", "end"]),
        "a JSON object may name fields with words the language reserves"
    );
    assert_eq!(
        both("values(json.parse(\"{\\\"if\\\": 1, \\\"end\\\": 2}\"))"),
        numbers(&[1.0, 2.0])
    );
    assert_eq!(
        both("keys({keys: 1, values: 2})"),
        texts(&["keys", "values"]),
        "a field may be named like the builtins that read it"
    );
}

#[test]
fn json_parsed_record_enumerates_and_duplicate_key_keeps_last() {
    assert_eq!(
        both("keys(json.parse(\"{\\\"b\\\": 2, \\\"a\\\": 1}\"))"),
        texts(&["b", "a"])
    );
    assert_eq!(
        both("values(json.parse(\"{\\\"b\\\": 2, \\\"a\\\": 1}\"))"),
        numbers(&[2.0, 1.0])
    );
    assert_eq!(
        both("keys(json.parse(\"{\\\"a\\\": 1, \\\"a\\\": 2}\"))"),
        texts(&["a"]),
        "a duplicate JSON key keeps one key entry"
    );
    assert_eq!(
        both("values(json.parse(\"{\\\"a\\\": 1, \\\"a\\\": 2}\"))"),
        numbers(&[2.0]),
        "a duplicate JSON key keeps the last value"
    );
}

#[test]
fn edge_unicode_keys_and_values_round_trip() {
    assert_eq!(both("keys({é: 1, 日本: 2})"), texts(&["é", "日本"]));
    assert_eq!(both("values({é: 1, 日本: 2})"), numbers(&[1.0, 2.0]));
}
