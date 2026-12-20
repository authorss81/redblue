//! Extended grapheme cluster helpers: `text.graphemes` and `text.grapheme_count`.
//!
//! `length` and `text.slice` count Unicode scalar values — `e` + U+0301 is two
//! characters and two scalars — and that contract stays exactly as it was. A
//! user-perceived glyph is a different measurement, so it has its own two
//! helpers: `text.graphemes` answers the list of clusters and
//! `text.grapheme_count` answers how many there are.
//!
//! Every assertion runs through both engines, because a dotted call that
//! answers in one and refuses in the other is the divergence this file exists
//! to catch.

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
    Value::Text(value.to_string())
}

/// A list of texts.
fn texts(values: &[&str]) -> Value {
    Value::list(values.iter().map(|value| text(value)).collect())
}

/// A combining mark stays attached to its base: `e` + U+0301 is two scalars
/// and one grapheme. A ZWJ family emoji is seven scalars and one grapheme.
#[test]
fn graphemes_and_grapheme_count_join_combining_and_zwj_clusters() {
    assert_eq!(
        both(r#"text.grapheme_count("e\u0301")"#),
        Value::Number(1.0)
    );
    assert_eq!(both(r#"text.graphemes("e\u0301")"#), texts(&["e\u{0301}"]));

    // U+1F468 ZWJ U+1F469 ZWJ U+1F467 ZWJ U+1F466 is one family glyph made of
    // seven scalar values.
    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";
    assert_eq!(
        both(&format!(r#"text.grapheme_count("{family}")"#)),
        Value::Number(1.0)
    );
    assert_eq!(
        both(&format!(r#"text.graphemes("{family}")"#)),
        texts(&[family])
    );

    // A plain ASCII text segments one per character, in order.
    assert_eq!(both(r#"text.graphemes("abc")"#), texts(&["a", "b", "c"]));
    assert_eq!(both(r#"text.grapheme_count("abc")"#), Value::Number(3.0));
}

/// The empty text has no graphemes and a count of zero; a singleton has one.
#[test]
fn edge_empty_and_singleton_text() {
    assert_eq!(both(r#"text.graphemes("")"#), Value::list(Vec::new()));
    assert_eq!(both(r#"text.grapheme_count("")"#), Value::Number(0.0));

    assert_eq!(both(r#"text.graphemes("a")"#), texts(&["a"]));
    assert_eq!(both(r#"text.grapheme_count("a")"#), Value::Number(1.0));

    // One cluster that is more than one scalar still counts as one.
    assert_eq!(both(r#"text.grapheme_count("\u00e9")"#), Value::Number(1.0));
}

/// Right-to-left text mixed with left-to-right text segments by cluster, not
/// by script: a Hebrew letter with its combining point is one grapheme beside
/// an unrelated Latin letter.
#[test]
fn edge_mixed_rtl_and_ltr_text_segments_by_cluster() {
    // Hebrew alef (U+05D0) followed by combining qamats (U+05B8).
    let alef_qamats = "\u{05D0}\u{05B8}";
    let mixed = format!("a{alef_qamats}b");
    assert_eq!(
        both(&format!(r#"text.grapheme_count("{mixed}")"#)),
        Value::Number(3.0)
    );
    assert_eq!(
        both(&format!(r#"text.graphemes("{mixed}")"#)),
        texts(&["a", alef_qamats, "b"])
    );

    // An Arabic letter with a combining fatha (U+064E) stays one cluster too.
    let arabic = "\u{0645}\u{064E}";
    assert_eq!(
        both(&format!(r#"text.grapheme_count("{arabic}")"#)),
        Value::Number(1.0)
    );

    // A newline is a boundary between clusters rather than swallowed by its
    // neighbours, including CRLF as one cluster.
    assert_eq!(both(r#"text.graphemes("a\nb")"#), texts(&["a", "\n", "b"]));
    assert_eq!(both(r#"text.grapheme_count("a\r\nb")"#), Value::Number(3.0));
}

/// Regional-indicator pairs are flags and each pair is a single grapheme.
#[test]
fn edge_flag_sequences_count_as_one_grapheme_each() {
    // U+1F1FA U+1F1F8 is the United States flag.
    let us = "\u{1F1FA}\u{1F1F8}";
    assert_eq!(
        both(&format!(r#"text.grapheme_count("{us}")"#)),
        Value::Number(1.0)
    );
    assert_eq!(both(&format!(r#"text.graphemes("{us}")"#)), texts(&[us]));

    // Two flags in a row are two clusters, not one run of four indicators.
    let both_flags = format!("{us}{}", "\u{1F1EC}\u{1F1E7}");
    assert_eq!(
        both(&format!(r#"text.grapheme_count("{both_flags}")"#)),
        Value::Number(2.0)
    );
    assert_eq!(
        both(&format!(r#"text.graphemes("{both_flags}")"#)),
        texts(&[us, "\u{1F1EC}\u{1F1E7}"])
    );

    // A keycap sequence is base digit + variation selector + enclosing keycap.
    let keycap = "1\u{FE0F}\u{20E3}";
    assert_eq!(
        both(&format!(r#"text.grapheme_count("{keycap}")"#)),
        Value::Number(1.0)
    );
    assert_eq!(
        both(&format!(r#"text.graphemes("{keycap}")"#)),
        texts(&[keycap])
    );
}

/// Scalar indexing is untouched: `length` and `text.slice` still count scalars,
/// so the grapheme helpers are additive rather than a silent rewrite.
#[test]
fn scalar_length_and_slice_stay_scalar() {
    assert_eq!(both(r#"length("e\u0301")"#), Value::Number(2.0));
    assert_eq!(both(r#"text.length("e\u0301")"#), Value::Number(2.0));
    assert_eq!(both(r#"text.slice("e\u0301abc", 0, 1)"#), text("e"));
    assert_eq!(both(r#"text.slice("e\u0301abc", 0, 2)"#), text("e\u{0301}"));
    assert_eq!(both(r#"text.slice("e\u0301abc", 2, 1)"#), text("a"));

    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";
    assert_eq!(both(&format!(r#"length("{family}")"#)), Value::Number(7.0));
    assert_eq!(
        both(&format!(r#"text.grapheme_count("{family}")"#)),
        Value::Number(1.0)
    );
}

/// Anything that is not a text is refused by name with a RuntimeError a
/// program can catch, rather than answered or panicked on.
#[test]
fn non_text_inputs_fail_cleanly_with_runtime_error() {
    for source in [
        r#"text.graphemes(1)"#,
        r#"text.graphemes(["a"])"#,
        r#"text.graphemes(nothing)"#,
        r#"text.graphemes(yes)"#,
        r#"text.graphemes()"#,
    ] {
        both_refuse(source, "graphemes");
    }

    for source in [
        r#"text.grapheme_count(1)"#,
        r#"text.grapheme_count(["a"])"#,
        r#"text.grapheme_count(nothing)"#,
        r#"text.grapheme_count(yes)"#,
        r#"text.grapheme_count()"#,
    ] {
        both_refuse(source, "grapheme_count");
    }

    // The refusal is a catchable RuntimeError, not a process abort.
    let caught = both(
        r#"set caught to "no"
try
    set bad to text.graphemes(1)
catch error
    set caught to "caught"
end
caught"#,
    );
    assert_eq!(caught, text("caught"));
}

/// A lone combining mark and repeated marks stay attached without inventing
/// an empty base cluster.
#[test]
fn edge_lone_and_stacked_combining_marks() {
    // A single combining acute with no base is one cluster.
    assert_eq!(both(r#"text.grapheme_count("\u0301")"#), Value::Number(1.0));
    assert_eq!(both(r#"text.graphemes("\u0301")"#), texts(&["\u{0301}"]));

    // Base + acute + cedilla is two scalar marks on one base but one cluster.
    let stacked = "e\u{0301}\u{0327}";
    assert_eq!(
        both(&format!(r#"text.grapheme_count("{stacked}")"#)),
        Value::Number(1.0)
    );
    assert_eq!(
        both(&format!(r#"text.graphemes("{stacked}")"#)),
        texts(&[stacked])
    );
}

/// Emoji modifiers and variation selectors belong to their base glyph and do
/// not split into extra clusters.
#[test]
fn edge_emoji_modifier_and_variation_selector_sequences() {
    // Thumbs up + skin-tone modifier is one grapheme of two scalars.
    let thumbs = "\u{1F44D}\u{1F3FB}";
    assert_eq!(
        both(&format!(r#"text.grapheme_count("{thumbs}")"#)),
        Value::Number(1.0)
    );
    assert_eq!(
        both(&format!(r#"text.graphemes("{thumbs}")"#)),
        texts(&[thumbs])
    );

    // A variation selector keeps its base: U+2764 U+FE0F is one cluster.
    let heart = "\u{2764}\u{FE0F}";
    assert_eq!(
        both(&format!(r#"text.grapheme_count("{heart}")"#)),
        Value::Number(1.0)
    );
    assert_eq!(
        both(&format!(r#"text.graphemes("{heart}")"#)),
        texts(&[heart])
    );
}

/// Non-text arguments are refused with an error result rather than answered
/// or panicking, on both the tree-walking and bytecode engines.
#[test]
fn edge_grapheme_helpers_reject_non_text_with_error_result() {
    for source in [
        "text.graphemes(42)",
        "text.graphemes([1, 2])",
        "text.graphemes(nothing)",
        "text.grapheme_count(42)",
        "text.grapheme_count({a: 1})",
        "text.grapheme_count(yes)",
    ] {
        assert!(
            redblue::run_source_value(source).is_err(),
            "tree-walker should refuse: {source}"
        );
        let chunk = compile_source(source)
            .unwrap_or_else(|error| panic!("source should compile: {source}\n{error:?}"));
        let mut vm = BytecodeVm::new();
        assert!(
            vm.run(&chunk).is_err(),
            "bytecode VM should refuse: {source}"
        );
    }
}
