//! Complete decimal stdlib API, explicit rounding modes, quantization and the
//! canonical key fix for F-054-02 (phase-319).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use redblue::bytecode::vm::BytecodeVm;
use redblue::decimal::Decimal;
use redblue::{Error, Value, ValueKind};

#[track_caller]
fn eval(source: &str) -> Value {
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    let mut vm = redblue::Vm::new();
    vm.run(&ast).expect("source should run")
}

#[track_caller]
fn eval_err(source: &str) -> Error {
    let tokens = redblue::lexer::Lexer::tokenize(source).expect("source should lex");
    let ast = redblue::parser::parse(tokens).expect("source should parse");
    let mut vm = redblue::Vm::new();
    vm.run(&ast).expect_err("source should have failed")
}

#[track_caller]
fn bytecode(source: &str) -> Value {
    let chunk = redblue::compile_source(source).expect("source should compile");
    let mut vm = BytecodeVm::new();
    vm.run(&chunk).expect("source should run on bytecode")
}

#[track_caller]
fn decimal(source: &str) -> Decimal {
    match eval(source).into_kind() {
        ValueKind::Decimal(decimal) => *decimal,
        other => panic!("`{source}` should answer a decimal, got {other:?}"),
    }
}

#[track_caller]
fn decimal_text(source: &str) -> String {
    let value = decimal(source);
    value.to_string()
}

#[track_caller]
fn runtime_message(source: &str) -> String {
    match eval_err(source) {
        Error::Runtime(message, span) => {
            assert!(span.is_known(), "`{source}` failed without a span");
            message
        }
        other => panic!("`{source}` should fail with a runtime error, got {other:?}"),
    }
}

fn hash_of(decimal: Decimal) -> u64 {
    let mut hasher = DefaultHasher::new();
    decimal.hash(&mut hasher);
    hasher.finish()
}

#[test]
fn edge_decimal_module_exposes_arithmetic_and_comparison_members() {
    assert_eq!(
        decimal_text("decimal.mul(decimal.from_text(\"1.25\"), decimal.from_text(\"4\"))"),
        "5"
    );
    assert_eq!(
        decimal_text("decimal.sub(decimal.from_text(\"1.25\"), decimal.from_text(\"4\"))"),
        "-2.75"
    );
    assert_eq!(
        decimal_text("decimal.div(decimal.from_text(\"1\"), decimal.from_text(\"8\"))"),
        "0.125"
    );
    assert_eq!(
        decimal_text("decimal.rem(decimal.from_text(\"7.5\"), decimal.from_text(\"2\"))"),
        "1.5"
    );
    assert_eq!(
        decimal_text("decimal.abs(decimal.from_text(\"-19.99\"))"),
        "19.99"
    );
    assert_eq!(
        decimal_text("decimal.neg(decimal.from_text(\"19.99\"))"),
        "-19.99"
    );
    assert_eq!(
        decimal_text("decimal.min(decimal.from_text(\"2.5\"), decimal.from_text(\"2.40\"))"),
        "2.4"
    );
    assert_eq!(
        decimal_text("decimal.max(decimal.from_text(\"2.5\"), decimal.from_text(\"2.40\"))"),
        "2.5"
    );
    for (source, expected) in [
        (
            "decimal.cmp(decimal.from_text(\"2.5\"), decimal.from_text(\"2.40\"))",
            1.0,
        ),
        (
            "decimal.cmp(decimal.from_text(\"2.40\"), decimal.from_text(\"2.5\"))",
            -1.0,
        ),
        (
            "decimal.cmp(decimal.from_text(\"2.50\"), decimal.from_text(\"2.5\"))",
            0.0,
        ),
    ] {
        match eval(source).into_kind() {
            ValueKind::Number(value) => assert_eq!(value, expected, "{source}"),
            other => panic!("cmp should answer a number, got {other:?}"),
        }
    }
}

#[test]
fn edge_every_rounding_mode_matches_boundary_vectors() {
    let vectors = [
        ("2.5", "0", "half_even", "2"),
        ("3.5", "0", "half_even", "4"),
        ("-2.5", "0", "half_even", "-2"),
        ("2.5", "0", "half_up", "3"),
        ("-2.5", "0", "half_up", "-3"),
        ("2.5", "0", "half_down", "2"),
        ("-2.5", "0", "half_down", "-2"),
        ("2.9", "0", "down", "2"),
        ("-2.9", "0", "down", "-2"),
        ("2.1", "0", "up", "3"),
        ("-2.1", "0", "up", "-3"),
        ("-1.5", "0", "floor", "-2"),
        ("-1.5", "0", "ceil", "-1"),
        ("1.5", "0", "floor", "1"),
        ("1.5", "0", "ceil", "2"),
    ];
    for (value, places, mode, expected) in vectors {
        let source = format!("decimal.round(decimal.from_text(\"{value}\"), {places}, \"{mode}\")");
        assert_eq!(decimal_text(&source), expected, "{source}");
    }
    assert_eq!(
        decimal_text("decimal.floor(decimal.from_text(\"-1.5\"))"),
        "-2"
    );
    assert_eq!(
        decimal_text("decimal.ceil(decimal.from_text(\"-1.5\"))"),
        "-1"
    );
}

#[test]
fn edge_div_with_mode_and_quantize_use_the_requested_tie_rule() {
    // 1 / 2^19 terminates at the nineteenth decimal place, so at eighteen
    // places the remainder is exactly one half and the tie rule decides.
    assert_eq!(
        decimal_text("decimal.div_with_mode(decimal.from_text(\"1\"), decimal.from_text(\"524288\"), \"down\")"),
        "0.000001907348632812"
    );
    assert_eq!(
        decimal_text("decimal.div_with_mode(decimal.from_text(\"1\"), decimal.from_text(\"524288\"), \"up\")"),
        "0.000001907348632813"
    );
    assert_eq!(
        decimal_text("decimal.quantize(decimal.from_text(\"1.005\"), 2, \"half_even\")"),
        "1.00"
    );
    assert_eq!(
        decimal_text("decimal.quantize(decimal.from_text(\"1.015\"), 2, \"half_even\")"),
        "1.02"
    );
    assert_eq!(
        decimal_text("decimal.quantize(decimal.from_text(\"1.005\"), 2, \"half_up\")"),
        "1.01"
    );
    assert_eq!(
        decimal_text("decimal.quantize(decimal.from_text(\"1.005\"), 2, \"half_down\")"),
        "1.00"
    );
}

#[test]
fn edge_from_text_trailing_zeros_share_display_hash_eq_and_counter_key() {
    let canonical = Decimal::parse("1.50").expect("1.50 parses");
    let short = Decimal::parse("1.5").expect("1.5 parses");
    assert_eq!(canonical, short);
    assert_eq!(canonical.to_string(), "1.5");
    assert_eq!(short.to_string(), "1.5");
    assert_eq!(hash_of(canonical), hash_of(short));

    match eval("decimal.to_text(decimal.from_text(\"1.50\"))").into_kind() {
        ValueKind::Text(text) => assert_eq!(text.as_str(), "1.5"),
        other => panic!("to_text should answer text, got {other:?}"),
    }
    assert_eq!(
        eval("collections.counter([decimal.from_text(\"1.50\"), decimal.from_text(\"1.5\")])")
            .to_string(),
        "{counts: [[1.5, 2]], missing: 0}"
    );
}

#[test]
fn edge_quantize_supports_bigint_backed_scales_above_eighteen() {
    let text = decimal_text("decimal.quantize(decimal.from_text(\"1.25\"), 25, \"half_even\")");
    assert_eq!(
        text, "1.2500000000000000000000000",
        "scale above 18 must be held exactly"
    );
    assert_eq!(
        eval(
            "decimal.quantize(decimal.from_text(\"1.25\"), 25, \"half_even\") is decimal.from_text(\"1.25\")"
        ),
        Value::YesNo(true),
        "a quantized decimal still compares equal to the same numeric value"
    );
    let message =
        runtime_message("decimal.quantize(decimal.from_text(\"1\"), 1001, \"half_even\")");
    assert!(
        message.contains("at most") && message.contains("places"),
        "scale past the precision bound must be a clean error, got: {message}"
    );
}

#[test]
fn edge_decimal_failures_are_descriptive_runtime_errors() {
    for (source, expected) in [
        ("decimal.div(decimal.from_text(\"1\"), decimal.from_text(\"0\"))", "Division by zero"),
        ("decimal.rem(decimal.from_text(\"1\"), decimal.from_text(\"0\"))", "Modulo by zero"),
        ("decimal.div_with_mode(decimal.from_text(\"1\"), decimal.from_text(\"0\"), \"half_even\")", "Division by zero"),
        ("decimal.mul(decimal.from_text(\"1\"), 2)", "requires a decimal"),
        ("decimal.mul(2, decimal.from_text(\"1\"))", "requires a decimal"),
        ("decimal.abs(\"1.25\")", "requires a decimal"),
        ("decimal.cmp(decimal.from_text(\"1\"), 1)", "requires a decimal"),
        ("decimal.div_with_mode(decimal.from_text(\"1\"), decimal.from_text(\"2\"), \"bankers\")", "rounding mode"),
        ("decimal.round(decimal.from_text(\"1.2\"), -1)", "whole number"),
        ("decimal.round(decimal.from_text(\"1.2\"), 1.5)", "whole number"),
        ("decimal.from_text(\"1e3\")", "exponent"),
        ("decimal.from_text(\"1.2.3\")", "more than one point"),
    ] {
        let message = runtime_message(source);
        assert!(
            message.contains(expected),
            "`{source}` should mention `{expected}`, got: {message}"
        );
    }
    assert!(eval_err("decimal.sum([decimal.from_text(\"1\"), 2])")
        .to_string()
        .contains("decimal.sum requires a list of decimals"));
}

#[test]
fn edge_financial_ledger_has_zero_float_drift() {
    // 10,000 payments of 0.01 are exactly 100.00, then 8.25% tax rounds to
    // 8.25 cents exactly: 108.25.
    let penny = Decimal::parse("0.01").expect("penny parses");
    let mut total = Decimal::zero();
    for _ in 0..10_000 {
        total = total.sum_with(penny.clone()).expect("the sum fits");
    }
    assert_eq!(total.to_string(), "100");
    let taxed = eval(
        "set subtotal to decimal.quantize(decimal.from_text(\"100\"), 2, \"half_even\")\n\
         set tax to decimal.quantize(decimal.mul(subtotal, decimal.from_text(\"0.0825\")), 2, \"half_even\")\n\
         decimal.to_text(subtotal + tax)",
    );
    assert_eq!(taxed.to_string(), "108.25");
    assert_eq!(total.to_string(), "100");
    // The same addition on the interpreter's decimals would drift if it ever
    // passed through f64.
    assert_ne!(0.1 + 0.2, 0.3);
}

#[test]
fn edge_decimal_module_matches_on_both_engines() {
    for source in [
        "decimal.mul(decimal.from_text(\"1.25\"), decimal.from_text(\"4\"))",
        "decimal.round(decimal.from_text(\"2.5\"), 0, \"half_even\")",
        "decimal.quantize(decimal.from_text(\"1.25\"), 25, \"half_even\")",
        "decimal.div_with_mode(decimal.from_text(\"1\"), decimal.from_text(\"524288\"), \"up\")",
        "decimal.from_text(\"1.50\") is decimal.from_text(\"1.5\")",
    ] {
        let walked = eval(source);
        let compiled = bytecode(source);
        assert_eq!(walked, compiled, "engines disagreed on `{source}`");
    }
}
