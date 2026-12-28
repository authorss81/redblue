//! Exact arbitrary-precision integers (`bigint`, phase-179).
//!
//! A `number` is an `f64` and stops being exact past 2^53. `bigint` is the
//! explicit checked promotion mode: values are arbitrary-precision signed
//! integers, arithmetic on them is exact, and a whole `number` promotes to a
//! `bigint` when the two are mixed.

use redblue::bytecode::vm::BytecodeVm;
use redblue::{Error, Value, ValueKind};

#[track_caller]
fn eval(source: &str) -> Value {
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    let mut vm = redblue::Vm::new();
    vm.run(&ast).expect("source should run")
}

#[track_caller]
fn eval_bytecode(source: &str) -> Value {
    let chunk = redblue::compile_source(source).expect("source should compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    vm.run(&chunk)
        .expect("source should run on the bytecode VM")
}

#[track_caller]
fn eval_err(source: &str) -> Error {
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    let mut vm = redblue::Vm::new();
    vm.run(&ast).expect_err("source should fail")
}

#[track_caller]
fn bytecode_err(source: &str) -> Error {
    let chunk = redblue::compile_source(source).expect("source should compile");
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    vm.run(&chunk)
        .expect_err("source should fail on the bytecode VM")
}

#[track_caller]
fn runtime_message(source: &str) -> String {
    match eval_err(source) {
        Error::Runtime(message, _) => message,
        other => panic!("`{source}` should fail with a Runtime error, got {other:?}"),
    }
}

#[track_caller]
fn assert_both_agree(source: &str, expected: &str) {
    assert_eq!(
        eval(source).to_string(),
        expected,
        "walking engine: {source}"
    );
    assert_eq!(
        eval_bytecode(source).to_string(),
        expected,
        "bytecode engine: {source}"
    );
}

#[track_caller]
fn outputs(source: &str) -> (Vec<String>, Vec<String>) {
    let ast =
        redblue::parser::parse(redblue::lexer::Lexer::tokenize(source).expect("source should lex"))
            .expect("source should parse");
    let (mut walker, outcome) = redblue::run_isolated(&ast);
    outcome.expect("source should run on the walking engine");
    let tree = walker.take_output();
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    vm.run(&redblue::compile_source(source).expect("source should compile"))
        .expect("source should run on the bytecode engine");
    (tree, vm.take_output())
}

#[track_caller]
fn assert_both_output(source: &str, expected: &[&str]) {
    let (tree, bytecode) = outputs(source);
    let expected: Vec<String> = expected.iter().map(|line| line.to_string()).collect();
    assert_eq!(tree, expected, "walking engine output: {source}");
    assert_eq!(bytecode, expected, "bytecode engine output: {source}");
}

#[test]
fn bigint_parses_and_adds_past_two_to_the_fifty_three() {
    assert_both_agree(
        r#"bigint.from_text("9007199254740993")"#,
        "9007199254740993",
    );
    assert_both_agree(
        r#"bigint.from_text("9007199254740993") + 1"#,
        "9007199254740994",
    );
    assert_both_agree(
        r#"bigint.from_text("9007199254740993") - 1"#,
        "9007199254740992",
    );
    match eval(r#"bigint.from_text("9007199254740993") + 1"#).into_kind() {
        ValueKind::BigInt(_) => {}
        other => panic!("bigint arithmetic should answer a bigint, got {other:?}"),
    }
    assert_eq!(
        eval(r#"type_of(bigint.from_text("9007199254740993"))"#).to_string(),
        "bigint"
    );
}

#[test]
fn edge_bigint_factorial_of_fifty_is_exact_on_both_engines() {
    let program = r#"
set product to bigint.from_number(1)
set i to 1
repeat 50 times
    set product to product * i
    set i to i + 1
end
say bigint.to_text(product)
set small to 1
set larger to product > 9007199254740992
say small < product
say larger
say bigint.from_text("1") is 1
say bigint.from_text("2") is not 1
say product is not 0
"#;
    assert_both_output(
        program,
        &[
            "30414093201713378043612608166064768844377641568960512000000000000",
            "yes",
            "yes",
            "yes",
            "yes",
            "yes",
        ],
    );
}

#[test]
fn edge_bigint_division_and_modulo_by_zero_fail_cleanly() {
    assert_eq!(
        runtime_message(r#"bigint.from_text("1") / bigint.from_text("0")"#),
        "Division by zero"
    );
    assert_eq!(
        runtime_message(r#"bigint.from_text("1") % bigint.from_text("0")"#),
        "Modulo by zero"
    );
    assert_eq!(
        runtime_message(r#"bigint.from_text("1") / 0"#),
        "Division by zero"
    );
    assert_eq!(
        runtime_message(r#"bigint.from_text("1") % 0"#),
        "Modulo by zero"
    );
    match bytecode_err(r#"bigint.from_text("1") / bigint.from_text("0")"#) {
        Error::Runtime(message, _) => assert_eq!(message, "Division by zero"),
        other => panic!("bytecode VM must fail with a Runtime error, got {other:?}"),
    }
    assert_both_output(
        r#"
set caught to no
try
    set bad to bigint.from_text("1") / bigint.from_text("0")
catch error
    set caught to yes
end
say caught
"#,
        &["yes"],
    );
    assert_both_agree(r#"bigint.from_text("-7") / 2"#, "-3");
    assert_both_agree(r#"bigint.from_text("-7") % 2"#, "-1");
    assert_both_agree(r#"4 / bigint.from_text("2")"#, "2");
    assert_both_agree(r#"4 % bigint.from_text("3")"#, "1");
    assert_both_agree(r#"4 % bigint.from_text("-3")"#, "1");
    assert_both_agree(r#"-4 / bigint.from_text("3")"#, "-1");
    assert_both_agree(r#"-4 % bigint.from_text("3")"#, "-1");
}

#[test]
fn edge_bigint_parsing_and_conversion_refuse_bad_input() {
    for text in [
        r#""""#, r#""1.2""#, r#""1e3""#, r#""12a""#, r#""+""#, r#""  ""#,
    ] {
        let source = format!("bigint.from_text({text})");
        assert!(
            matches!(eval_err(&source), Error::Runtime(_, _)),
            "{source} must fail with a runtime error"
        );
    }
    assert!(matches!(
        eval_err("bigint.from_number(1.5)"),
        Error::Runtime(_, _)
    ));
    assert!(matches!(
        eval_err("bigint.from_number(-0.5)"),
        Error::Runtime(_, _)
    ));
    assert!(matches!(
        eval_err("bigint.from_text(1)"),
        Error::Runtime(_, _)
    ));
    assert!(matches!(
        eval_err("bigint.to_text(1)"),
        Error::Runtime(_, _)
    ));
    assert!(matches!(
        eval_err(r#"bigint.from_text("1") * 1.5"#),
        Error::Runtime(_, _)
    ));
    assert!(matches!(
        eval_err(r#"bigint.from_text("1") + "x""#),
        Error::Runtime(_, _)
    ));
    assert!(matches!(
        eval_err(r#"bigint.from_text("很久")"#),
        Error::Runtime(_, _)
    ));
    assert!(matches!(
        bytecode_err(r#"bigint.from_text("1") * 1.5"#),
        Error::Runtime(_, _)
    ));
    for source in [
        "bigint.from_text()",
        "bigint.from_number()",
        "bigint.to_text()",
        "bigint.to_number()",
        "bigint.abs()",
    ] {
        assert!(
            matches!(eval_err(source), Error::Runtime(_, _)),
            "{source} must refuse a missing argument"
        );
    }
}

#[test]
fn edge_bigint_zero_one_negatives_and_mixed_boundaries() {
    assert_both_agree(r#"bigint.from_text("-0")"#, "0");
    assert_both_agree(r#"bigint.from_text("+00042")"#, "42");
    assert_both_agree(r#"bigint.from_text(" 42 ")"#, "42");
    assert_both_agree("bigint.from_text(\"0\") + 0", "0");
    assert_both_agree("bigint.from_text(\"0\") - 1", "-1");
    assert_both_agree(
        "-bigint.from_text(\"9007199254740993\")",
        "-9007199254740993",
    );
    assert_both_agree(
        "bigint.from_text(\"9007199254740993\") * -1",
        "-9007199254740993",
    );
    assert_both_agree(
        "abs(bigint.from_text(\"-9007199254740993\"))",
        "9007199254740993",
    );
    assert_both_agree(
        "bigint.from_text(\"9223372036854775807\") + 1",
        "9223372036854775808",
    );
    assert_both_agree(
        "bigint.from_text(\"-9223372036854775808\") - 1",
        "-9223372036854775809",
    );
    assert_both_agree(
        "bigint.from_number(9223372036854775807) + 1",
        "9223372036854775809",
    );
    assert_both_agree(
        "bigint.from_text(\"100000000000000000000\") / bigint.from_text(\"3\")",
        "33333333333333333333",
    );
    assert_both_agree(
        "bigint.from_text(\"100000000000000000000\") % bigint.from_text(\"3\")",
        "1",
    );
    assert_both_agree(
        "bigint.from_text(\"99999999999999999999999999999999999999\") * bigint.from_text(\"99999999999999999999999999999999999999\")",
        "9999999999999999999999999999999999999800000000000000000000000000000000000001",
    );
    assert_both_agree(r#"bigint.from_text("1") < 1.5"#, "yes");
    assert_both_agree(r#"bigint.from_text("1") > 1.5"#, "no");
    assert_both_agree(r#"1.5 > bigint.from_text("1")"#, "yes");
    assert_both_agree(
        r#"bigint.from_text("9007199254740993") == 9007199254740992"#,
        "no",
    );
    assert_both_agree(
        r#"bigint.from_text("9007199254740993") > 9007199254740992"#,
        "yes",
    );
    assert_both_agree("bigint.from_text(\"42\") == 42", "yes");
    assert_both_agree("42 == bigint.from_text(\"42\")", "yes");
    assert_both_agree(
        "bigint.to_text(bigint.from_text(\"123456789012345678901234567890\"))",
        "123456789012345678901234567890",
    );
    assert_both_agree(
        "sort([bigint.from_text(\"10\"), bigint.from_text(\"2\"), bigint.from_text(\"-1\")])",
        "[-1, 2, 10]",
    );
    assert_both_agree("bigint.from_text(\"42\") is in [42]", "yes");
    assert_both_agree("42 is in [bigint.from_text(\"42\")]", "yes");
    assert_both_agree("[bigint.from_text(\"42\")] == [42]", "yes");
    assert_both_agree(
        "groupby([42, bigint.from_text(\"42\")])",
        "[{key: 42, items: [42, 42]}]",
    );
    assert_both_agree(
        "bigint.to_number(bigint.from_text(\"9007199254740993\"))",
        "9007199254740992",
    );
    assert!(matches!(
        eval_err("bigint.to_number(bigint.from_text(\"1000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000\"))"),
        Error::Runtime(_, _)
    ));
}

#[test]
fn edge_bigint_magnitude_growth_is_refused_on_both_engines() {
    let squaring = r#"
set x to bigint.from_number(2)
repeat 20 times
    set x to x * x
end
say bigint.to_text(x)
"#;
    match eval_err(squaring) {
        Error::Limit(_, message, _) => assert_eq!(message, "The bigint is too large"),
        other => panic!("walking engine must refuse oversized growth with a Limit, got {other:?}"),
    }
    match bytecode_err(squaring) {
        Error::Limit(_, message, _) => assert_eq!(message, "The bigint is too large"),
        other => panic!("bytecode engine must refuse oversized growth with a Limit, got {other:?}"),
    }
    let largest = "9".repeat(9_000);
    let over = "9".repeat(9_001);
    let add_over = format!("bigint.from_text(\"{largest}\") + 1");
    match eval_err(&add_over) {
        Error::Limit(_, message, _) => assert_eq!(message, "The bigint is too large"),
        other => panic!("addition past the limb cap must fail with a Limit, got {other:?}"),
    }
    let parse_over = format!("bigint.from_text(\"{over}\")");
    match eval_err(&parse_over) {
        Error::Limit(_, message, _) => assert_eq!(message, "The bigint is too large"),
        other => panic!("parsing past the limb cap must fail with a Limit, got {other:?}"),
    }
    assert_both_agree(
        &format!("bigint.to_text(bigint.from_text(\"{largest}\") - 1)"),
        &format!("{}8", &largest[..largest.len() - 1]),
    );
}
