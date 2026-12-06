//! Character-indexed slicing and searching of text.
//!
//! `length` already counts Unicode scalar values rather than UTF-8 bytes, so a
//! character index is the unit a program can measure. `slice`, `index_of`,
//! `last_index_of` and `count` use the same unit, which is what keeps
//! `text.slice("héllo", 1, 2)` from cutting a `é` in half.
//!
//! Every test runs through both engines. The builtin is shared, but a dispatcher
//! that answered in one engine and refused in the other is exactly the
//! divergence these tests exist to catch.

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

/// Runs `source` on both engines and asserts they answer the same value.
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
    let walked = redblue::run_source_value(source)
        .expect_err("the tree-walker should have refused the program")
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
        .expect_err("the bytecode VM should have refused the program")
        .to_string();
    assert!(
        compiled.contains(needle),
        "the bytecode VM's refusal does not mention '{needle}':\n{source}\n{compiled}"
    );
}

/// A text value.
fn text(value: &str) -> Value {
    Value::Text(Box::new(value.to_string()))
}

/// The `slice` and search examples, in characters rather than bytes.
#[test]
fn edge_slice_and_search_count_unicode_scalars() {
    assert_eq!(both(r#"text.slice("a1b22c", 1, 2)"#), text("1b"));
    assert_eq!(both(r#"text.slice("héllo", 1, 2)"#), text("él"));
    assert_eq!(both(r#"text.slice("日本語", 1, 1)"#), text("本"));
    assert_eq!(both(r#"text.slice("a😀b", 1, 1)"#), text("😀"));
    assert_eq!(both(r#"text.slice("héllo", 1, 2)"#), text("él"));

    assert_eq!(both(r#"text.index_of("a1b22c", "b")"#), Value::Number(2.0));
    // SPEC.md and README.md both document `"a1b22c"` as answering 2: its only
    // `b` is at index 2. This pins the documented value so the comment cannot
    // drift out of step with the implementation again.
    assert_eq!(
        both(r#"text.last_index_of("a1b22c", "b")"#),
        Value::Number(2.0)
    );
    // `"a1b2b"` is five characters and its last `b` is at index 4. The phase
    // prompt's `3` is an arithmetic slip; a character index is what SPEC.md
    // promises, so this pins the character position rather than the slip.
    assert_eq!(
        both(r#"text.last_index_of("a1b2b", "b")"#),
        Value::Number(4.0)
    );
    assert_eq!(both(r#"text.count("banana", "a")"#), Value::Number(3.0));
    assert_eq!(
        both(r#"text.count("héllo héllo", "é")"#),
        Value::Number(2.0)
    );

    // The indices are characters, not bytes: `語` starts at character index 2
    // in `"日本語"` but at byte offset 6, so a byte-indexed answer would say 6.
    assert_eq!(both(r#"text.index_of("日本語", "語")"#), Value::Number(2.0));
    // `é` in `"héllo"` is precomposed, so its byte offset happens to equal its
    // character index (1); this pins the ASCII-prefix case, not the divergence.
    assert_eq!(both(r#"text.index_of("héllo", "é")"#), Value::Number(1.0));
    assert_eq!(both(r#"text.index_of("a😀b", "😀")"#), Value::Number(1.0));
}

/// The boundaries a reader reaches first: empty text, one character, index zero
/// and the last index, and a zero-length slice.
#[test]
fn edge_empty_one_character_and_boundary_indices() {
    assert_eq!(both(r#"text.slice("", 0, 0)"#), text(""));
    assert_eq!(both(r#"text.index_of("", "x")"#), Value::Nothing());
    assert_eq!(both(r#"text.last_index_of("", "x")"#), Value::Nothing());
    assert_eq!(both(r#"text.count("", "x")"#), Value::Number(0.0));

    assert_eq!(both(r#"text.slice("a", 0, 1)"#), text("a"));
    assert_eq!(both(r#"text.slice("a", 1, 0)"#), text(""));
    assert_eq!(both(r#"text.index_of("a", "a")"#), Value::Number(0.0));
    assert_eq!(both(r#"text.last_index_of("a", "a")"#), Value::Number(0.0));
    assert_eq!(both(r#"text.count("a", "a")"#), Value::Number(1.0));

    assert_eq!(both(r#"text.slice("abc", 0, 0)"#), text(""));
    assert_eq!(both(r#"text.slice("abc", 0, 3)"#), text("abc"));
    assert_eq!(both(r#"text.slice("abc", 3, 0)"#), text(""));
    // `-0.0` reads as 0 under the `>= 0` rule for both indices.
    assert_eq!(both(r#"text.slice("abc", -0.0, 1)"#), text("a"));
    assert_eq!(both(r#"text.slice("abc", 0, -0.0)"#), text(""));

    // A needle at the first and at the last position, and one that is not there.
    assert_eq!(
        both(r#"text.index_of("abcabc", "abc")"#),
        Value::Number(0.0)
    );
    assert_eq!(
        both(r#"text.last_index_of("abcabc", "abc")"#),
        Value::Number(3.0)
    );
    assert_eq!(both(r#"text.index_of("abc", "z")"#), Value::Nothing());
    assert_eq!(both(r#"text.last_index_of("abc", "z")"#), Value::Nothing());
    assert_eq!(both(r#"text.count("abc", "z")"#), Value::Number(0.0));

    // Non-overlapping occurrences, as `count` promises.
    assert_eq!(both(r#"text.count("aaaa", "aa")"#), Value::Number(2.0));
}

/// Every documented refusal is a catchable `RuntimeError` naming the function
/// and the argument that was wrong.
#[test]
fn edge_slice_and_search_refuse_bad_arguments() {
    both_refuse(r#"text.slice(5, 0, 1)"#, "slice");
    both_refuse(r#"text.slice(5, 0, 1)"#, "needs text, a start index");

    both_refuse(r#"text.slice("abc", "1", 1)"#, "slice");
    both_refuse(r#"text.slice("abc", "1", 1)"#, "start");
    both_refuse(r#"text.slice("abc", 0, "1")"#, "length");

    both_refuse(r#"text.slice("abc", -1, 1)"#, "slice");
    both_refuse(r#"text.slice("abc", -1, 1)"#, "start");
    both_refuse(r#"text.slice("abc", 0, -1)"#, "slice");
    both_refuse(r#"text.slice("abc", 0, -1)"#, "length");
    both_refuse(r#"text.slice("abc", 1.5, 1)"#, "start");
    both_refuse(r#"text.slice("abc", 0, 1.5)"#, "length");
    both_refuse(r#"text.slice("abc", 0, 1e30)"#, "length");
    // `length` is accepted on its own, but adding it to `start` overflows.
    both_refuse(
        r#"text.slice("a", 1, 1.8446744073709552e19)"#,
        "the start and length are too large",
    );

    // An index past the end, at the start and at the end of the slice.
    both_refuse(r#"text.slice("abc", 4, 0)"#, "slice");
    both_refuse(r#"text.slice("abc", 4, 0)"#, "start");
    both_refuse(r#"text.slice("abc", 2, 2)"#, "slice");
    both_refuse(r#"text.slice("abc", 2, 2)"#, "length");
    // `start` may equal the text length only when `length` is zero.
    both_refuse(r#"text.slice("abc", 3, 1)"#, "length");

    // A needle has to be text, and it has to be non-empty.
    both_refuse(r#"text.index_of("abc", 1)"#, "index_of");
    both_refuse(r#"text.index_of("abc", 1)"#, "needle");
    both_refuse(r#"text.index_of(1, "a")"#, "index_of");
    both_refuse(r#"text.index_of(1, "a")"#, "text");
    both_refuse(r#"text.index_of("abc", "")"#, "index_of");
    both_refuse(r#"text.index_of("abc", "")"#, "needle");
    both_refuse(r#"text.last_index_of("abc", "")"#, "last_index_of");
    both_refuse(r#"text.last_index_of("abc", "")"#, "needle");
    both_refuse(r#"text.count("abc", "")"#, "count");
    both_refuse(r#"text.count("abc", "")"#, "needle");
    both_refuse(r#"text.count("abc", [])"#, "count");
    both_refuse(r#"text.count("abc", [])"#, "needle");
}

/// A slice that starts inside the text returns the requested inner characters,
/// and a full slice of a multi-byte text keeps every scalar intact.
#[test]
fn edge_slice_inner_and_full_character_ranges() {
    assert_eq!(both(r#"text.slice("abc", 2, 1)"#), text("c"));
    assert_eq!(both(r#"text.slice("abcdef", 2, 3)"#), text("cde"));
    assert_eq!(both(r#"text.slice("日本語", 0, 3)"#), text("日本語"));
    assert_eq!(both(r#"text.slice("a😀b", 0, 3)"#), text("a😀b"));
}

/// A single character is found at its first and last positions, and a
/// multi-character needle is found by the position where it starts.
#[test]
fn edge_search_single_character_ends_and_multi_character_needle() {
    assert_eq!(both(r#"text.index_of("abcabc", "c")"#), Value::Number(2.0));
    assert_eq!(
        both(r#"text.last_index_of("abcabc", "c")"#),
        Value::Number(5.0)
    );
    assert_eq!(both(r#"text.index_of("abcabc", "bc")"#), Value::Number(1.0));
    assert_eq!(
        both(r#"text.last_index_of("abcabc", "bc")"#),
        Value::Number(4.0)
    );
    assert_eq!(both(r#"text.count("abababa", "aba")"#), Value::Number(2.0));
}

/// The search refusals that the happy-path suite does not reach still name the
/// function and the bad argument on both engines.
#[test]
fn edge_search_and_huge_start_refuse_bad_arguments() {
    both_refuse(r#"text.last_index_of("abc", 1)"#, "last_index_of");
    both_refuse(r#"text.last_index_of("abc", 1)"#, "needle");
    both_refuse(r#"text.count("abc", 1)"#, "count");
    both_refuse(r#"text.count("abc", 1)"#, "needle");

    let error = run_source_value(r#"text.slice("abc", 1e30, 0)"#)
        .expect_err("an oversized start must be refused");
    assert!(error.to_string().contains("slice"), "{error}");
    assert!(error.to_string().contains("start"), "{error}");
    both_refuse(r#"text.slice("abc", 1e30, 0)"#, "slice");
    both_refuse(r#"text.slice("abc", 1e30, 0)"#, "start");
}
