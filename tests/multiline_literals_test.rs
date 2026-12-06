//! Newlines are insignificant inside list and record literals at the three
//! positions `docs/GRAMMAR.md` documents: after the opening bracket, after a
//! comma, and before the closing bracket. A newline anywhere else inside a
//! literal is still a positioned parser error, never a panic.

use redblue::bytecode::vm::BytecodeVm;
use redblue::parser::{parse, Program};
use redblue::{run_isolated, Error, Value, ValueKind};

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
        match (value.expect("a multiline record literal should run")).kind() {
            ValueKind::Record(fields) => {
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
            match (value.expect("an empty multiline record should run")).kind() {
                ValueKind::Record(fields) => assert!(fields.is_empty(), "the record stays empty"),
                other => panic!("expected a record, got {other:?}"),
            }
        }
    }
}

#[test]
fn edge_single_field_trailing_comma_and_nesting() {
    let source = "set r to {\n  a: [\n    1,\n    {b: 2},\n  ],\n}\nr\n";
    for value in [run_tree(source), run_bytecode(source)] {
        match (value.expect("nested multiline literals should run")).kind() {
            ValueKind::Record(fields) => {
                assert_eq!(fields.len(), 1);
                let (key, value) = fields.iter().next().expect("one field");
                assert_eq!(key, "a");
                let ValueKind::List(items) = (value).kind() else {
                    panic!("a should be a list");
                };
                assert_eq!(items.len(), 2);
                assert!(matches!(items[1].kind(), ValueKind::Record(_)));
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
    for (source, closer) in [
        ("set xs to [\n  1,\n  2\n", "RightBracket"),
        ("set r to {\n  a: 1,\n  b: 2\n", "RightBrace"),
    ] {
        match parse_error(source) {
            Error::Parser(message, span) => {
                assert!(
                    span.is_known(),
                    "{source:?} must be reported at a position, got {span:?}"
                );
                assert!(
                    message.contains(&format!("Expected {closer}")) && message.contains("Eof"),
                    "{source:?} must name the missing closer, not a comma, got {message:?}"
                );
            }
            other => panic!("{source:?} should be a Parser error, got {other:?}"),
        }
    }
}

#[test]
fn edge_a_newline_before_a_comma_is_refused() {
    for source in ["set xs to [1\n, 2]\n", "set r to {a: 1\n, b: 2}\n"] {
        assert!(
            matches!(parse_error(source), Error::Parser(_, _)),
            "{source:?} must be a positioned parser error, not an accepted literal"
        );
    }
}

#[test]
fn edge_comments_and_blank_lines_between_items_are_accepted() {
    let source = "set xs to [\n  // first\n  1, // one\n\n  2,\n  // last\n]\nxs\n";
    for value in [run_tree(source), run_bytecode(source)] {
        assert_eq!(
            value.expect("comments and blank lines between items should be accepted"),
            Value::list(vec![Value::Number(1.0), Value::Number(2.0)])
        );
    }
}

#[test]
fn edge_deeply_nested_multiline_literals() {
    let source = "set xs to [\n  {\n    a: [\n      1,\n      2,\n    ],\n  },\n]\nxs\n";
    for value in [run_tree(source), run_bytecode(source)] {
        let value = value.expect("three levels of multiline literals should run");
        let ValueKind::List(items) = (value).kind() else {
            panic!("the outer literal is a list");
        };
        let ValueKind::Record(fields) = items[0].kind() else {
            panic!("the inner literal is a record");
        };
        let ValueKind::List(inner) = fields.iter().next().expect("one field").1.kind() else {
            panic!("the innermost literal is a list");
        };
        assert_eq!(inner.len(), 2);
    }
}

#[test]
fn edge_unicode_text_across_lines() {
    let source = "set xs to [\n  \"日本語 🎉\",\n  \"quote: \\\"\",\n]\nxs\n";
    for value in [run_tree(source), run_bytecode(source)] {
        assert_eq!(
            value.expect("unicode and escapes across lines should be preserved"),
            Value::list(vec![
                Value::Text(Box::new("日本語 🎉".to_string())),
                Value::Text(Box::new("quote: \"".to_string())),
            ])
        );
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
