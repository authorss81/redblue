//! `bytes`: fixed-width, endian-explicit, bounds-checked packing.
//!
//! The finding these tests pin: `bytes` had `from_text`, `text` and `write` and
//! nothing else, so a program that has to read a length prefix out of a binary
//! file — a bytecode header, a network packet, a zip directory — had no way to
//! turn four bytes into the number they encode. The roadmap entry
//! (`docs/FUTURE_ROADMAP_AND_DEFERRED.md`, phase 167) names the gap as
//! `buffer.read_u32_be(offset)`; this file pins the language surface that
//! closes it.
//!
//! Every value crosses the real language boundary, never a Rust helper: a
//! helper called directly from a test is green whether or not a program can
//! reach it, which is how the whole builtin surface once stayed broken while
//! the suite passed.

use redblue::bytecode::compile_source;
use redblue::bytecode::vm::BytecodeVm;
use redblue::{Error, Value};

#[track_caller]
fn eval(source: &str) -> Value {
    redblue::run_source_value(source)
        .unwrap_or_else(|error| panic!("should have run, failed with {error:?}\n{source}"))
}

#[track_caller]
fn eval_err(source: &str) -> Error {
    redblue::run_source(source).expect_err("source should have failed")
}

fn runtime_message(error: &Error) -> &str {
    match error {
        Error::Runtime(message, _) => message,
        other => panic!("expected a Runtime error, got {other:?}"),
    }
}

fn bytes(values: &[u8]) -> Value {
    Value::list(values.iter().map(|b| Value::Number(*b as f64)).collect())
}

fn list_literal(values: &[u8]) -> String {
    let mut source = String::from("[");
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            source.push_str(", ");
        }
        source.push_str(&value.to_string());
    }
    source.push(']');
    source
}

/// What each engine prints for `source`, so the two can be compared literally.
#[track_caller]
fn say_on_both_engines(source: &str) -> (String, String) {
    let tokens = redblue::lexer::Lexer::tokenize(source)
        .unwrap_or_else(|error| panic!("{source} should lex: {error:?}"));
    let program = redblue::parser::parse(tokens)
        .unwrap_or_else(|error| panic!("{source} should parse: {error:?}"));

    let (mut walker, outcome) = redblue::run_isolated(&program);
    outcome.unwrap_or_else(|error| panic!("the walker refused:\n{source}\n{error:?}"));
    let walked = walker.take_output().join("\n");

    let chunk =
        compile_source(source).unwrap_or_else(|error| panic!("{source} should compile: {error:?}"));
    let mut vm = BytecodeVm::new();
    vm.set_echo(false);
    vm.run(&chunk)
        .unwrap_or_else(|error| panic!("the bytecode VM refused:\n{source}\n{error:?}"));
    let compiled = vm.take_output().join("\n");

    (walked, compiled)
}

/// Every width, both orders, through a buffer that is exactly as long as the
/// values written into it. The pinned numbers are the ones that differ between
/// little- and big-endian, so a write that ignored the order and read back the
/// same way could not pass.
#[test]
fn edge_pack_round_trips_every_width_and_order() {
    let buffer = eval("bytes.create(32)");
    assert_eq!(
        buffer,
        bytes(&[0; 32]),
        "bytes.create should answer a zero-filled byte list of the size asked for"
    );

    // offset, name, value, expected bytes
    let rows: &[(usize, &str, f64, &[u8])] = &[
        (0, "u8", 0.0, &[0x00]),
        (1, "u8", 255.0, &[0xff]),
        (2, "u16_le", 0x1234 as f64, &[0x34, 0x12]),
        (4, "u16_be", 0x1234 as f64, &[0x12, 0x34]),
        (6, "u32_le", 0x1234_5678 as f64, &[0x78, 0x56, 0x34, 0x12]),
        (10, "u32_be", 0x1234_5678 as f64, &[0x12, 0x34, 0x56, 0x78]),
        (
            14,
            "u64_le",
            4822678189205111.0,
            &[0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x00],
        ),
        (
            24,
            "u64_be",
            4822678189205111.0,
            &[0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77],
        ),
    ];

    for (offset, name, value, expected) in rows {
        let written = eval(&format!("bytes.write_{name}({buffer}, {offset}, {value})"));
        // The write lands at `offset` and nowhere else: the bytes before and
        // after it are still zero, and the ones it covers are exactly `expected`.
        let mut want = vec![0u8; 32];
        want[*offset..*offset + expected.len()].copy_from_slice(expected);
        assert_eq!(
            written,
            bytes(&want),
            "bytes.write_{name} at {offset} wrote the wrong bytes for {value}"
        );

        let read = eval(&format!("bytes.read_{name}({written}, {offset})"));
        assert_eq!(
            read,
            Value::Number(*value),
            "bytes.read_{name} did not answer the value bytes.write_{name} was given"
        );
    }
}

/// The last byte of the buffer is in bounds and the one after it is not, for
/// every width. A read that returned a wrapped or truncated number instead of
/// refusing would be the panic the check exists to prevent, one layer down.
#[test]
fn edge_out_of_bounds_and_negative_offsets_are_catchable_runtime_errors() {
    let buffer = eval("bytes.create(4)");
    let empty = list_literal(&[]);
    let four = list_literal(&[1, 2, 3, 4]);

    // In bounds, so these must answer rather than fail.
    assert_eq!(
        eval(&format!("bytes.read_u32_be({four}, 0)")),
        Value::Number(0x0102_0304 as f64)
    );
    assert_eq!(
        eval(&format!("bytes.read_u8({four}, 3)")),
        Value::Number(4.0)
    );

    for (source, needle) in [
        // One byte past the last whole value.
        (format!("bytes.read_u32_be({four}, 1)"), "out of bounds"),
        (format!("bytes.read_u8({four}, 4)"), "out of bounds"),
        (format!("bytes.read_u64_le({four}, 0)"), "out of bounds"),
        (format!("bytes.read_u8({empty}, 0)"), "out of bounds"),
        (format!("bytes.read_u16_le({four}, -1)"), "offset"),
        (format!("bytes.read_u16_le({four}, 1.5)"), "offset"),
        // A write has the same bound as a read: there is no room to put it.
        (format!("bytes.write_u32_le({four}, 1, 1)"), "out of bounds"),
        (format!("bytes.write_u8({empty}, 0, 1)"), "out of bounds"),
        // And the buffer argument is a byte list, not a text or a number.
        (r#"bytes.read_u16_le("abcd", 0)"#.into(), "byte list"),
        (
            format!("bytes.read_u16_le({buffer}, 0, 0)"),
            "bytes.read_u16_le",
        ),
    ] {
        let error = eval_err(&source);
        let message = runtime_message(&error);
        assert!(
            message.contains(needle),
            "the refusal for `{source}` should mention '{needle}', it said: {message}"
        );
    }
}

/// A width is a promise about how many bits fit. Every value outside it is a
/// refusal naming the call, never a wrapped byte.
#[test]
fn edge_write_refuses_values_that_do_not_fit_the_width() {
    let buffer = eval("bytes.create(8)");

    for (source, needle) in [
        (format!("bytes.write_u8({buffer}, 0, 256)"), "u8"),
        (format!("bytes.write_u8({buffer}, 0, -1)"), "u8"),
        (format!("bytes.write_u8({buffer}, 0, 1.5)"), "whole number"),
        (format!("bytes.write_u16_le({buffer}, 0, 65536)"), "65535"),
        (format!("bytes.write_u16_be({buffer}, 0, -1)"), "65535"),
        (
            format!("bytes.write_u32_le({buffer}, 0, 4294967296)"),
            "4294967295",
        ),
        (
            format!("bytes.write_u64_le({buffer}, 0, 18446744073709551616)"),
            "18446744073709551615",
        ),
        (r#"bytes.write_u16_le("abcd", 0, 1)"#.into(), "byte list"),
    ] {
        let error = eval_err(&source);
        let message = runtime_message(&error);
        assert!(
            message.contains(needle),
            "the refusal for `{source}` should mention '{needle}', it said: {message}"
        );
    }

    // The largest value each width can hold is accepted, and it survives the
    // round trip: the check is on the value, not on a cast that would wrap.
    for (name, value) in [
        ("u8", 255.0),
        ("u16_le", 65535.0),
        ("u32_be", 4294967295.0),
        ("u64_le", 9007199254740992.0),
    ] {
        let round_trip =
            format!("bytes.read_{name}(bytes.write_{name}(bytes.create(8), 0, {value}), 0)");
        assert_eq!(
            eval(&round_trip),
            Value::Number(value),
            "{name} did not round-trip its own maximum"
        );
    }
}

/// A buffer is a length a program chooses, so both ends of the range are
/// refusals rather than an allocation: zero is a legal (empty) buffer, and a
/// size past the cap is refused by name instead of reserving the memory.
#[test]
fn edge_create_answers_zero_filled_buffers_and_refuses_bad_sizes() {
    assert_eq!(eval("bytes.create(0)"), bytes(&[]));
    assert_eq!(eval("bytes.create(1)"), bytes(&[0]));
    assert_eq!(eval("bytes.create(3)"), bytes(&[0, 0, 0]));

    for (source, needle) in [
        ("bytes.create(-1)", "size"),
        ("bytes.create(1.5)", "whole number"),
        ("bytes.create(16777217)", "16777216"),
        (r#"bytes.create("4")"#, "size"),
    ] {
        let error = eval_err(source);
        let message = runtime_message(&error);
        assert!(
            message.contains(needle),
            "the refusal for `{source}` should mention '{needle}', it said: {message}"
        );
    }
}

/// Redblue numbers are `f64`, so a 64-bit value above 2^53 has no exact
/// representation. Answering the nearest one would be a silent corruption in a
/// bytecode offset, so it is a refusal that says so.
#[test]
fn edge_read_u64_beyond_the_exact_range_is_refused() {
    // 2^53 exactly: representable, so it answers.
    let exact = list_literal(&[0, 0x20, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        eval(&format!("bytes.read_u64_be({exact}, 0)")),
        Value::Number(9007199254740992.0)
    );

    // 2^53 + 2: the next value an f64 can even hold, and it is one that the
    // 64-bit word really contains — so the answer is not the number in the
    // bytes, and that is exactly the case a refusal is for.
    let inexact = list_literal(&[0, 0x20, 0, 0, 0, 0, 0, 2]);
    let error = eval_err(&format!("bytes.read_u64_be({inexact}, 0)"));
    let message = runtime_message(&error);
    assert!(
        message.contains("9007199254740992"),
        "the refusal should name the largest exact whole number, it said: {message}"
    );
}

/// Both engines answer the same bytes. `rb run` is the tree-walking
/// interpreter and `rb vm` the bytecode VM; one dispatch table feeds both, and
/// this is the test that says so out loud.
#[test]
fn edge_both_engines_pack_and_read_the_same_bytes() {
    let source = r#"
set b to bytes.create(8)
set b to bytes.write_u16_le(b, 0, 513)
set b to bytes.write_u16_be(b, 2, 513)
set b to bytes.write_u32_le(b, 4, 16909060)
say hex.encode(b)
say bytes.read_u16_le(b, 0)
say bytes.read_u16_be(b, 2)
say bytes.read_u32_le(b, 4)
say bytes.create(0)
"#;

    let (walked, compiled) = say_on_both_engines(source);
    assert_eq!(
        walked, "0102020104030201\n513\n513\n16909060\n[]",
        "the walker answered the wrong bytes"
    );
    assert_eq!(
        compiled, walked,
        "the bytecode VM and the walker disagreed on the same program"
    );
}
