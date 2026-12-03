//! Newlines are insignificant inside list and record literals at the three
//! positions `docs/GRAMMAR.md` documents: after the opening bracket, after a
//! comma, and before the closing bracket. A newline anywhere else inside a
//! literal is still a positioned parser error, never a panic.

use redblue::bytecode::vm::BytecodeVm;
use redblue::parser::{parse, Program};
use redblue::{run_isolated, Error, Value};

fn parse_source(source: &str) -> Program {
    let tokens = redblue::lexer::Lexer::tokenize(source)
        .unwrap_or_else(|e| panic!("{source:?} should lex: {e}"));
    parse(tokens).unwrap_or_else(|e| panic!("{source:?} should parse: {e}"))
}

fn run_tree(source: &str) -> Result<Value, Error> {
    let program = parse_source(source);
    run_isolated(&program).1
}

fn run_bytecode(source: &str) -> Result<Value, Error> {
    let program = parse_source(source);
    let chunk = redblue::bytecode::compile_program(&program)
        .unwrap_or_else(|e| panic!("{source:?} should compile: {e}"));
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    vm.run(&chunk)
}

#[test]
fn multiline_list_and_record_literals_run_on_both_engines() {
    let list_source = "set xs to [\n  1,\n  2,\n]\nxs\n";
    for value in [run_tree(list_source), run_bytecode(list_source)] {
        assert_eq!(
            value.expect("a multiline list literal should run"),
            Value::list(vec![Value::Number(1.0), Value::Number(2.0)])
        );
    }

    let record_source = "set r to {\n  a: 1,\n  b: 2\n}\nr\n";
    for value in [run_tree(record_source), run_bytecode(record_source)] {
        match value.expect("a multiline record literal should run") {
            Value::Record(fields) => {
                let keys: Vec<&str> = fields.iter().map(|(k, _)| k.as_str()).collect();
                assert_eq!(keys, vec!["a", "b"], "fields keep insertion order");
            }
            other => panic!("expected a record, got {other:?}"),
        }
    }
}

fn parse_error(source: &str) -> Error {
    let tokens = redblue::lexer::Lexer::tokenize(source)
        .unwrap_or_else(|e| panic!("{source:?} should lex: {e}"));
    parse(tokens).expect_err("source should fail to parse")
}

fn assert_positioned_parser_error(source: &str) {
    match parse_error(source) {
        Error::Parser(message, span) => {
            assert!(!message.is_empty(), "{source:?} needs a message");
            assert!(
                span.is_known(),
                "{source:?} must be reported at a position, got {span:?}"
            );
        }
        other => panic!("{source:?} should be a Parser error, got {other:?}"),
    }
}

#[test]
fn edge_empty_literals_span_lines() {
    for source in ["set xs to [\n]\nxs\n", "set xs to [\n\n]\nxs\n"] {
        for value in [run_tree(source), run_bytecode(source)] {
            assert_eq!(
                value.expect("an empty multiline list should run"),
                Value::list(vec![])
            );
        }
    }
    for source in ["set r to {\n}\nr\n", "set r to {\n\n}\nr\n"] {
        for value in [run_tree(source), run_bytecode(source)] {
            match value.expect("an empty multiline record should run") {
                Value::Record(fields) => assert!(fields.is_empty(), "the record stays empty"),
                other => panic!("expected a record, got {other:?}"),
            }
        }
    }
}

#[test]
fn edge_single_field_trailing_comma_and_nesting() {
    let source = "set r to {\n  a: [\n    1,\n    {b: 2},\n  ],\n}\nr\n";
    for value in [run_tree(source), run_bytecode(source)] {
        match value.expect("nested multiline literals should run") {
            Value::Record(fields) => {
                assert_eq!(fields.len(), 1);
                let (key, value) = fields.iter().next().expect("one field");
                assert_eq!(key, "a");
                let Value::List(items) = value else {
                    panic!("a should be a list");
                };
                assert_eq!(items.len(), 2);
                assert!(matches!(&items[1], Value::Record(_)));
            }
            other => panic!("expected a record, got {other:?}"),
        }
    }
}

#[test]
fn edge_crlf_and_a_comment_after_the_opening_bracket() {
    let source = "set xs to [ // a comment\r\n  1,\r\n  2,\r\n]\r\nxs\r\n";
    for value in [run_tree(source), run_bytecode(source)] {
        assert_eq!(
            value.expect("CRLF and a comment should both be accepted"),
            Value::list(vec![Value::Number(1.0), Value::Number(2.0)])
        );
    }
}

#[test]
fn edge_a_missing_comma_or_a_newline_mid_expression_is_refused() {
    for source in [
        "set xs to [1\n2]\n",
        "set r to {a: 1\nb: 2}\n",
        "set xs to [1 +\n2]\n",
        "set r to {a:\n1}\n",
    ] {
        assert_positioned_parser_error(source);
    }
}

#[test]
fn edge_unclosed_multiline_literals_are_positioned_parser_errors() {
    for source in ["set xs to [\n  1,\n  2\n", "set r to {\n  a: 1,\n  b: 2\n"] {
        assert_positioned_parser_error(source);
    }
}

#[test]
fn edge_multiline_literals_format_idempotently_and_still_parse() {
    for source in [
        "set xs to [\n  1,\n  2,\n]\n",
        "set r to {\n  a: 1,\n  b: 2\n}\n",
    ] {
        let once = redblue::formatter::format(source)
            .unwrap_or_else(|e| panic!("{source:?} should format: {e}"));
        let twice = redblue::formatter::format(&once)
            .unwrap_or_else(|e| panic!("{once:?} should format again: {e}"));
        assert_eq!(once, twice, "{source:?} must format idempotently");
        parse_source(&once);
        run_tree(&once).expect("the formatted tree-walk program should run");
        run_bytecode(&once).expect("the formatted bytecode program should run");
    }
}
