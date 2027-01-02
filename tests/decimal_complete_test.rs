//! Complete decimal stdlib API, explicit rounding modes, quantization and the
//! canonical key fix for F-054-02 (phase-319).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use redblue::bytecode::vm::BytecodeVm;
use redblue::decimal::{Decimal, RoundingMode};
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
    assert_eq!(
        decimal_text("decimal.round(decimal.from_text(\"2.5\"), \"half_even\")"),
        "2",
        "a rounding mode as the second argument rounds to zero places"
    );
    assert_eq!(
        decimal_text("decimal.round(decimal.from_text(\"2.5\"))"),
        "3",
        "the default is zero places with ties away from zero"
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
        ("decimal.quantize(decimal.from_text(\"1.2\"), \"up\")", "whole number"),
        (
            "decimal.abs(decimal.from_text(\"-170141183460469231731687303715884105728\"))",
            "too small to make positive",
        ),
        (
            "decimal.neg(decimal.from_text(\"-170141183460469231731687303715884105728\"))",
            "too large to negate",
        ),
        ("decimal.round(decimal.from_text(\"1\"), 19, \"half_even\")", "at most 18"),
        (
            "decimal.round(decimal.from_text(\"2.5\"), \"up\", 5)",
            "takes no third argument",
        ),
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

#[test]
fn edge_wide_quantized_decimals_compose_through_every_operation() {
    let quarter = "decimal.quantize(decimal.from_text(\"1.25\"), 25, \"half_even\")";
    assert_eq!(decimal(quarter).to_string(), "1.2500000000000000000000000");
    for (source, expected) in [
        (
            format!("decimal.mul({quarter}, decimal.from_text(\"4\"))"),
            "5",
        ),
        (
            format!("decimal.sub({quarter}, decimal.from_text(\"0.25\"))"),
            "1",
        ),
        (
            format!("decimal.sum([{quarter}, {quarter}])"),
            "2.5",
        ),
        (
            "decimal.div(decimal.quantize(decimal.from_text(\"1\"), 25, \"half_even\"), decimal.from_text(\"8\"))".to_string(),
            "0.125",
        ),
        (
            "decimal.rem(decimal.quantize(decimal.from_text(\"7.5\"), 25, \"half_even\"), decimal.from_text(\"2\"))".to_string(),
            "1.5",
        ),
        (
            "decimal.div(decimal.quantize(decimal.from_text(\"1\"), 25, \"half_even\"), decimal.from_text(\"3\"))".to_string(),
            "0.333333333333333333",
        ),
        (
            "decimal.div_with_mode(decimal.quantize(decimal.from_text(\"1\"), 25, \"half_even\"), decimal.from_text(\"3\"), \"up\")".to_string(),
            "0.333333333333333334",
        ),
        (
            "decimal.abs(decimal.quantize(decimal.from_text(\"-3.75\"), 25, \"half_even\"))".to_string(),
            "3.75",
        ),
        (
            "decimal.neg(decimal.quantize(decimal.from_text(\"3.75\"), 25, \"half_even\"))".to_string(),
            "-3.75",
        ),
        (
            "decimal.floor(decimal.quantize(decimal.from_text(\"-1.51\"), 25, \"half_even\"))".to_string(),
            "-2",
        ),
        (
            "decimal.ceil(decimal.quantize(decimal.from_text(\"-1.51\"), 25, \"half_even\"))".to_string(),
            "-1",
        ),
        (
            "decimal.round(decimal.quantize(decimal.from_text(\"-1.5\"), 25, \"half_even\"), 0, \"half_even\")".to_string(),
            "-2",
        ),
    ] {
        let expected = Decimal::parse(expected).expect("expected decimal parses");
        assert_eq!(
            decimal(&source),
            expected,
            "wide arithmetic disagreed for `{source}`"
        );
    }
    assert_eq!(
        eval(&format!(
            "decimal.cmp({quarter}, decimal.from_text(\"1.25\"))"
        )),
        Value::Number(0.0)
    );
    assert_eq!(
        eval(&format!(
            "decimal.min({quarter}, decimal.from_text(\"1.20\")) is decimal.from_text(\"1.20\")"
        )),
        Value::YesNo(true)
    );
}

#[test]
fn edge_decimal_rejects_wide_overflow_and_wide_division_by_zero() {
    assert!(
        Decimal::parse("0.0000000000000000001").is_err(),
        "parsing beyond MAX_SCALE must be an error, not a rounded value"
    );
    assert!(
        Decimal::parse("1e3").is_err(),
        "exponent notation is not exact decimal syntax"
    );
    let one = Decimal::parse("1").expect("one parses");
    assert!(
        one.quantized_with_mode(1001, RoundingMode::HalfEven)
            .is_err(),
        "quantizing past MAX_PRECISION must return an error"
    );
    assert!(
        one.divide_with_mode(Decimal::zero(), RoundingMode::HalfEven)
            .is_err(),
        "wide division by zero must return an error"
    );
    let message = runtime_message(
        "decimal.div(decimal.quantize(decimal.from_text(\"1\"), 25, \"half_even\"), decimal.from_text(\"0\"))",
    );
    assert!(
        message.contains("Division by zero"),
        "wide division by zero should name the failure, got: {message}"
    );
    let message =
        runtime_message("decimal.quantize(decimal.from_text(\"1\"), 1001, \"half_even\")");
    assert!(
        message.contains("places"),
        "excess quantize precision should name the bound, got: {message}"
    );
}

#[test]
fn edge_canonical_negative_zero_and_wide_quantize_share_key() {
    let negative_zero = Decimal::parse("-0.00").expect("negative zero parses");
    assert_eq!(negative_zero, Decimal::zero());
    assert_eq!(negative_zero.to_string(), "0");
    assert_eq!(negative_zero.canonical_text(), "0");
    assert_eq!(hash_of(negative_zero.clone()), hash_of(Decimal::zero()));

    let short = Decimal::parse("1").expect("one parses");
    let wide = short
        .quantized_with_mode(25, RoundingMode::HalfEven)
        .expect("scale 25 is supported");
    assert_eq!(wide, short);
    assert_eq!(hash_of(wide.clone()), hash_of(short));
    assert_eq!(wide.canonical_text(), "1");
    assert_eq!(wide.to_string(), "1.0000000000000000000000000");
}

#[test]
fn edge_bigint_backed_decimals_use_the_wide_storage_path() {
    // Quantizing 1.25 to fifty places gives a mantissa of 1.25 × 10^50, which
    // exceeds i128::MAX, so the value is stored in `wide: Some(BigInt)` rather
    // than the small-mantissa field. Every operation must still be exact.
    let wide_source = "decimal.quantize(decimal.from_text(\"1.25\"), 50, \"half_even\")";
    let wide = decimal(wide_source);
    assert_eq!(
        wide.to_string(),
        format!("1.25{}", "0".repeat(48)),
        "a BigInt-backed decimal must display all fifty places"
    );
    assert_eq!(
        eval(&format!("decimal.to_number({wide_source})")),
        Value::Number(1.25),
        "a BigInt-backed decimal must convert back to its f64 value"
    );
    assert_eq!(
        eval(&format!("decimal.to_number(decimal.neg({wide_source}))")),
        Value::Number(-1.25)
    );
    for (source, expected) in [
        (
            format!("decimal.mul({wide_source}, decimal.from_text(\"4\"))"),
            "5",
        ),
        (
            format!("decimal.sub({wide_source}, decimal.from_text(\"0.25\"))"),
            "1",
        ),
        (
            format!("decimal.sum([{wide_source}, {wide_source}])"),
            "2.5",
        ),
        (
            format!("decimal.div({wide_source}, decimal.from_text(\"0.5\"))"),
            "2.5",
        ),
        (
            format!("decimal.rem({wide_source}, decimal.from_text(\"0.5\"))"),
            "0.25",
        ),
        (format!("decimal.abs(decimal.neg({wide_source}))"), "1.25"),
        (format!("decimal.neg({wide_source})"), "-1.25"),
        (format!("decimal.floor({wide_source})"), "1"),
        (format!("decimal.ceil({wide_source})"), "2"),
        (
            format!("decimal.round({wide_source}, 0, \"half_even\")"),
            "1",
        ),
        (
            format!("decimal.min({wide_source}, decimal.from_text(\"1.20\"))"),
            "1.2",
        ),
        (
            format!("decimal.max({wide_source}, decimal.from_text(\"1.20\"))"),
            "1.25",
        ),
    ] {
        let expected = Decimal::parse(expected).expect("expected decimal parses");
        assert_eq!(
            decimal(&source),
            expected,
            "BigInt-backed arithmetic disagreed for `{source}`"
        );
    }
    for (source, expected) in [
        (
            format!("decimal.cmp({wide_source}, decimal.from_text(\"1.25\"))"),
            Value::Number(0.0),
        ),
        (
            format!("decimal.cmp({wide_source}, decimal.from_text(\"1.20\"))"),
            Value::Number(1.0),
        ),
        (
            format!("{wide_source} is decimal.from_text(\"1.25\")"),
            Value::YesNo(true),
        ),
    ] {
        assert_eq!(
            eval(&source),
            expected,
            "BigInt-backed comparison disagreed for `{source}`"
        );
    }

    let short = Decimal::parse("1.25").expect("1.25 parses");
    assert_eq!(wide.canonical_text(), "1.25");
    assert_eq!(hash_of(wide.clone()), hash_of(short.clone()));
    assert_eq!(
        eval(&format!(
            "collections.counter([{wide_source}, decimal.from_text(\"1.25\")])"
        )),
        eval("collections.counter([decimal.from_text(\"1.25\"), decimal.from_text(\"1.250\")])"),
        "counter keys must agree for the wide and ordinary spellings"
    );
    assert_eq!(
        eval(&format!(
            "collections.counter([{{amount: {wide_source}}}, {{amount: decimal.from_text(\"1.25\")}}])"
        )),
        eval("collections.counter([{amount: decimal.from_text(\"1.25\")}, {amount: decimal.from_text(\"1.250\")}])"),
        "record keys holding a wide decimal must hash and compare canonically"
    );
    let negative_wide = decimal(&format!("decimal.neg({wide_source})"));
    assert_eq!(
        negative_wide.canonical_text(),
        "-1.25",
        "wide negation must keep the canonical key"
    );
    assert_ne!(
        hash_of(negative_wide.clone()),
        hash_of(short.clone()),
        "sign must distinguish the wide hash keys"
    );
}

#[test]
fn edge_wide_scale_repairs_to_number_and_max_precision_boundary() {
    // Scale 400 makes 10^scale overflow f64; converting back to a number must
    // go through the exact value rather than `inf / inf` (NaN).
    assert_eq!(
        eval("decimal.to_number(decimal.quantize(decimal.from_text(\"1\"), 400, \"half_even\"))"),
        Value::Number(1.0),
        "to_number must not form 10^400 as an f64"
    );
    assert_eq!(
        eval(
            "decimal.to_number(decimal.quantize(decimal.from_text(\"1.25\"), 400, \"half_even\"))"
        ),
        Value::Number(1.25)
    );
    let max_text = decimal_text("decimal.quantize(decimal.from_text(\"1\"), 1000, \"half_even\")");
    assert_eq!(max_text.len(), 1002, "1. plus 1000 places");
    assert!(max_text.starts_with("1."));
    assert!(max_text[2..].bytes().all(|byte| byte == b'0'));
    assert_eq!(
        eval("decimal.to_number(decimal.quantize(decimal.from_text(\"1\"), 1000, \"half_even\"))"),
        Value::Number(1.0)
    );

    // Values whose exact magnitude leaves the f64 range must convert to a
    // deliberate infinity, and tiny values to zero, never NaN.
    let max =
        Decimal::parse("170141183460469231731687303715884105727").expect("the i128 maximum parses");
    let mut huge = max
        .quantized_with_mode(50, RoundingMode::HalfEven)
        .expect("scale 50 is supported");
    assert!(huge.to_f64().is_finite());
    for _ in 0..4 {
        let operand = huge.clone();
        huge = huge.product(operand).expect("the wide product fits");
    }
    let overflowed = huge.to_f64();
    assert!(
        overflowed.is_infinite() && !overflowed.is_nan(),
        "huge wide decimals must overflow to infinity, got {overflowed}"
    );
    let message = runtime_message(
        "set base to decimal.quantize(decimal.from_text(\"170141183460469231731687303715884105727\"), 50, \"half_even\")\n\
         set a to decimal.mul(base, base)\n\
         set b to decimal.mul(a, a)\n\
         set c to decimal.mul(b, b)\n\
         set d to decimal.mul(c, c)\n\
         decimal.to_number(d)",
    );
    assert!(
        message.contains("decimal.to_number") && message.contains("too large"),
        "decimal.to_number overflow must name the decimal and the range, got: {message}"
    );
    let mut tiny = Decimal::parse("0.000000000000000001")
        .expect("1e-18 parses")
        .quantized_with_mode(25, RoundingMode::HalfEven)
        .expect("scale 25 is supported");
    for _ in 0..5 {
        let operand = tiny.clone();
        tiny = tiny.product(operand).expect("the wide product fits");
    }
    let underflowed = tiny.to_f64();
    assert_eq!(
        underflowed, 0.0,
        "tiny wide decimals must underflow to zero"
    );
}
