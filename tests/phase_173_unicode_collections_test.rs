//! Phase 173: Unicode scalar slicing, list bounds, collection equality,
//! copy-on-write list mutation and JSON object-member parsing parity between
//! the tree-walker and bytecode VM.
//!
//! Redblue measures text in Unicode scalar values (`length`, `text.slice`,
//! `text.index_of`, `text.last_index_of`, `text.count`), and both engines must
//! answer the same scalar slice for emoji, RTL text, combining marks, CJK and
//! ZWJ sequences. Lists are values: a derived list shares no mutable storage
//! with its source, including across the two-item inline storage boundary and
//! for nested elements. List bounds errors and empty collection equality are
//! structural and identical on both engines.

use redblue::bytecode::compile_source;
use redblue::bytecode::vm::BytecodeVm;
use redblue::{run_source_value, Value};

/// The tree-walking engine's value for `source`.
#[track_caller]
fn tree(source: &str) -> Value {
    run_source_value(source)
        .unwrap_or_else(|error| panic!("tree-walker should run:\n{source}\n{error:?}"))
}

/// The bytecode engine's value for `source`.
#[track_caller]
fn bytecode(source: &str) -> Value {
    let chunk = compile_source(source)
        .unwrap_or_else(|error| panic!("source should compile:\n{source}\n{error:?}"));
    let mut vm = BytecodeVm::new();
    vm.run(&chunk)
        .unwrap_or_else(|error| panic!("bytecode VM should run:\n{source}\n{error:?}"))
}

/// Runs `source` on both engines and returns the shared value.
#[track_caller]
fn both(source: &str) -> Value {
    let walked = tree(source);
    let compiled = bytecode(source);
    assert_eq!(
        walked, compiled,
        "the two engines disagree about the value of:\n{source}"
    );
    walked
}

/// Runs `source` on both engines and asserts both refuse it with `needle`.
#[track_caller]
fn both_refuse(source: &str, needle: &str) {
    let walked = run_source_value(source)
        .expect_err("tree-walker should refuse the program")
        .message()
        .to_string();
    assert!(
        walked.contains(needle),
        "the tree-walker's refusal does not mention '{needle}':\n{source}\n{walked}"
    );

    let chunk = compile_source(source)
        .unwrap_or_else(|error| panic!("source should compile:\n{source}\n{error:?}"));
    let mut vm = BytecodeVm::new();
    let compiled = vm
        .run(&chunk)
        .expect_err("bytecode VM should refuse the program")
        .message()
        .to_string();
    assert!(
        compiled.contains(needle),
        "the bytecode VM's refusal does not mention '{needle}':\n{source}\n{compiled}"
    );
}

/// A text value.
fn text(value: &str) -> Value {
    Value::Text(value.to_string())
}

#[test]
fn edge_json_keys_with_colons_round_trip_on_both_engines() {
    let parsed = both(
        r#"set r to json.parse("{\"a:b\": 1, \"c\": \"x:y\", \"nested\": {\"k:q\": [2, 3]}}")
json.stringify(r)"#,
    );
    assert_eq!(
        parsed,
        text(r#"{"a:b": 1, "c": "x:y", "nested": {"k:q": [2, 3]}}"#)
    );
    let keys = both(
        r#"set r to json.parse("{\"a:b\": 1, \"c\": \"x:y\"}")
keys(r)"#,
    );
    assert_eq!(keys.to_string(), "[a:b, c]");
    let values = both(
        r#"set r to json.parse("{\"a:b\": 1, \"c\": \"x:y\"}")
values(r)"#,
    );
    assert_eq!(values.to_string(), "[1, x:y]");
}

#[test]
fn edge_json_pair_scanner_respects_escaped_quotes_and_backslashes() {
    // A colon that follows an escaped quote is still inside the quoted key, so
    // the pair scanner must consume `\"` as one escaped quote instead of
    // closing the key early. Likewise `\\` is one literal backslash and does
    // not escape the colon that follows it. Both keys round-trip unchanged.
    let parsed = both(
        r#"set r to json.parse("{\"a\\\"b:c\": 1, \"a\\\\:b\": 2}")
json.stringify(r)"#,
    );
    assert_eq!(parsed, text(r#"{"a\"b:c": 1, "a\\:b": 2}"#));

    let keys = both(
        r#"set r to json.parse("{\"a\\\"b:c\": 1, \"a\\\\:b\": 2}")
keys(r)"#,
    );
    assert_eq!(keys.to_string(), "[a\"b:c, a\\:b]");
}

#[test]
fn edge_json_member_without_outside_colon_is_refused() {
    // `split_json_pair` returns `None` when a member has no colon outside its
    // quoted key. That is malformed input and must be refused with the named
    // error, never silently dropped from the parsed record.
    // The braces are assembled by concatenation so the source literal is not
    // mistaken for a `{expr}` interpolation before `json.parse` sees it.
    both_refuse(r#"json.parse("{" + "\"a\"" + "}")"#, "Invalid JSON object");
    both_refuse(r#"json.parse("{\"a\": 1, \"b\"}")"#, "Invalid JSON object");
    // A colon that lives inside the key is not a separator on its own.
    both_refuse(
        r#"json.parse("{" + "\"a:b\"" + "}")"#,
        "Invalid JSON object",
    );
}

#[test]
fn edge_json_unterminated_string_is_refused() {
    // The shared string scanner returns `None` when a quoted run never closes,
    // so a key whose closing quote is escaped or a value without a closing
    // quote is refused with the named error, never split at a colon that the
    // scanner still considers string data.
    let unterminated_key = r#"json.parse("{" + "\"a\\\": 1}")"#;
    assert!(
        run_source_value(unterminated_key).is_err(),
        "an unterminated quoted key must be refused"
    );
    both_refuse(unterminated_key, "Invalid JSON object");
    both_refuse(r#"json.parse("{" + "\"a\": \"b}")"#, "Invalid JSON string");
}

#[test]
fn edge_unicode_slice_parity_emoji_rtl_combining_cjk_and_zwj() {
    assert_eq!(both(r#"text.slice("😀a", 0, 1)"#), text("😀"));
    assert_eq!(both(r#"text.slice("😀a", 1, 1)"#), text("a"));
    assert_eq!(both(r#"text.slice("مرحبا", 1, 2)"#), text("رح"));
    assert_eq!(both(r#"text.slice("日本語", 1, 2)"#), text("本語"));

    // A combining mark is its own scalar, so scalar slicing keeps `e` and the
    // mark separate and never cuts either UTF-8 sequence in half.
    assert_eq!(both(r#"text.slice("e\u0301x", 0, 2)"#), text("e\u{0301}"));
    assert_eq!(both(r#"text.slice("e\u0301x", 1, 1)"#), text("\u{0301}"));
    assert_eq!(both(r#"text.slice("e\u0301x", 2, 1)"#), text("x"));
    assert_eq!(both(r#"length("e\u0301")"#), Value::Number(2.0));

    // A ZWJ family emoji is seven scalars: four people joined by three ZWJs.
    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";
    let family_source = format!(r#""{family}x""#);
    assert_eq!(
        both(&format!("length({family_source})")),
        Value::Number(8.0)
    );
    assert_eq!(
        both(&format!("text.slice({family_source}, 0, 1)")),
        text("\u{1F468}")
    );
    assert_eq!(
        both(&format!("text.slice({family_source}, 7, 1)")),
        text("x")
    );
    assert_eq!(
        both(&format!("text.slice({family_source}, 0, 7)")),
        text(family)
    );
    assert_eq!(
        both(&format!("text.index_of({family_source}, \"x\")")),
        Value::Number(7.0)
    );
    assert_eq!(
        both(&format!(
            "text.last_index_of({family_source} + {family_source}, \"x\")"
        )),
        Value::Number(15.0)
    );
    assert_eq!(
        both(&format!(
            "text.count({family_source} + {family_source}, {family_source})"
        )),
        Value::Number(2.0)
    );
}

#[test]
fn edge_list_negative_and_out_of_bounds_errors_agree() {
    assert_eq!(both("[10, 20, 30][0]"), Value::Number(10.0));
    assert_eq!(both("[10, 20, 30][-1]"), Value::Number(30.0));
    assert_eq!(both("[10, 20, 30][-3]"), Value::Number(10.0));
    assert_eq!(
        both("set xs to [7]\nset i to -1\nxs[i]"),
        Value::Number(7.0)
    );

    both_refuse("set xs to []\nsay xs[0]", "out of bounds");
    both_refuse("set xs to []\nsay xs[-1]", "the list is empty");
    both_refuse("set xs to [1]\nsay xs[1]", "valid indexes are 0 to 0");
    both_refuse("set xs to [1]\nsay xs[-2]", "valid indexes are 0 to 0");
    both_refuse("set xs to [1, 2]\nsay xs[0.5]", "whole number");
    both_refuse("set xs to [1, 2]\nsay xs[-0.5]", "whole number");
    both_refuse("set xs to [1, 2]\nsay xs[1e300]", "out of bounds");
    both_refuse("set xs to [1, 2]\nsay xs[-1e300]", "out of bounds");
    both_refuse("set xs to [1, 2]\nsay xs[\"0\"]", "Index must be a number");
    both_refuse("set xs to 5\nsay xs[0]", "Cannot index non-list");
}

#[test]
fn edge_mutated_slice_copies_do_not_alias_sources() {
    let cases = [
        (
            "set xs to [1, 2, 3]\nset ys to take(xs, 2)\nappend(\"ys\", 9)\n[xs, ys]",
            "[[1, 2, 3], [1, 2, 9]]",
        ),
        (
            "set xs to [1, 2, 3]\nset ys to skip(xs, 1)\nappend(\"ys\", 9)\n[xs, ys]",
            "[[1, 2, 3], [2, 3, 9]]",
        ),
        (
            "set xs to [1, 2, 3]\nset ys to reverse(xs)\nappend(\"ys\", 9)\n[xs, ys]",
            "[[1, 2, 3], [3, 2, 1, 9]]",
        ),
        (
            "set xs to [3, 1, 2]\nset ys to sort(xs)\nappend(\"ys\", 9)\n[xs, ys]",
            "[[3, 1, 2], [1, 2, 3, 9]]",
        ),
        (
            "set xs to [1, 2]\nset ys to push(xs, 3)\nappend(\"ys\", 9)\n[xs, ys]",
            "[[1, 2], [1, 2, 3, 9]]",
        ),
        (
            "set xs to [1, 2, 3]\nset ys to map(xs, to (x) give back x + 1 end)\nappend(\"ys\", 9)\n[xs, ys]",
            "[[1, 2, 3], [2, 3, 4, 9]]",
        ),
        (
            "set xs to [1, 2, 3]\nset ys to filter(xs, to (x) give back x > 1 end)\nappend(\"ys\", 9)\n[xs, ys]",
            "[[1, 2, 3], [2, 3, 9]]",
        ),
        (
            "set xs to [1, 2, 3]\nset ys to chain(xs, [4])\nappend(\"ys\", 9)\n[xs, ys]",
            "[[1, 2, 3], [1, 2, 3, 4, 9]]",
        ),
        (
            "set xs to [1, 2, 3]\nset ys to enumerate(xs)\nappend(\"ys\", 9)\n[xs, ys]",
            "[[1, 2, 3], [[0, 1], [1, 2], [2, 3], 9]]",
        ),
        (
            "set xs to [1, 2]\nset ys to xs\nappend(\"xs\", 3)\n[xs, ys]",
            "[[1, 2, 3], [1, 2]]",
        ),
        (
            "set xs to [1, 2, 3]\nset ys to take(xs, 3)\nappend(\"ys\", 4)\n[xs, ys]",
            "[[1, 2, 3], [1, 2, 3, 4]]",
        ),
        (
            "set r to {a: 1}\nset xs to [r]\nset y to xs[0]\nset y.a to 2\n[xs[0].a, y.a, r.a]",
            "[1, 2, 1]",
        ),
        (
            "set m to [[1, 2], [3, 4]]\nset row to m[0]\nappend(\"row\", 5)\n[m, row]",
            "[[[1, 2], [3, 4]], [1, 2, 5]]",
        ),
        (
            "set r to {a: 1, b: 2}\nset ks to keys(r)\nappend(\"ks\", \"c\")\n[keys(r), ks]",
            "[[a, b], [a, b, c]]",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(
            both(source).to_string(),
            expected,
            "mutating a derived value leaked into its source for:\n{source}"
        );
    }
}

#[test]
fn edge_empty_collection_equality_is_structural() {
    assert_eq!(both("[] == []"), Value::YesNo(true));
    assert_eq!(both("[] != []"), Value::YesNo(false));
    assert_eq!(both("{} == {}"), Value::YesNo(true));
    assert_eq!(both("[] == {}"), Value::YesNo(false));
    assert_eq!(both("[[], {}] == [[], {}]"), Value::YesNo(true));
    assert_eq!(both("[[], {}] == [{}, []]"), Value::YesNo(false));
    assert_eq!(both("{a: [], b: {}} == {b: {}, a: []}"), Value::YesNo(true));
    assert_eq!(both("keys({}) == []"), Value::YesNo(true));
    assert_eq!(both("values({}) == []"), Value::YesNo(true));

    assert_eq!(
        both("collections.deque([]) == collections.deque([])"),
        Value::YesNo(true)
    );
    assert_eq!(
        both("collections.deque([]) != collections.deque([1])"),
        Value::YesNo(true)
    );
    assert_eq!(
        both("collections.deque([1, 2]) == collections.deque([1, 2])"),
        Value::YesNo(true)
    );
    assert_eq!(
        both("collections.deque([1, 2]) == collections.deque([2, 1])"),
        Value::YesNo(false)
    );
    assert_eq!(
        both(
            "set q to collections.pop_left(collections.deque([1])).deque\n\
             q == collections.deque([])"
        ),
        Value::YesNo(true)
    );
    assert_eq!(
        both("collections.counter([]) == collections.counter([])"),
        Value::YesNo(true)
    );
    assert_eq!(
        both("collections.counter([]) != collections.counter([1])"),
        Value::YesNo(true)
    );
    assert_eq!(
        both("collections.defaultdict([]) == collections.defaultdict([])"),
        Value::YesNo(true)
    );
    assert_eq!(
        both("collections.defaultdict([]) == collections.defaultdict({})"),
        Value::YesNo(false)
    );
}
