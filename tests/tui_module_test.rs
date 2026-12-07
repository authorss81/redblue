//! The `tui` module renders terminal layout deterministically.
//!
//! TUI rendering is a pure function of its arguments: a frame, a split, a
//! gauge, a list and an event poll all answer text (or a selected index) that a
//! test can pin exactly. Nothing here touches a real terminal, so every answer
//! is reproducible on both engines.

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

/// Runs `source` on both engines and asserts they answer the same text, then
/// returns the tree-walker's value.
#[track_caller]
fn both(source: &str) -> Value {
    let walked = tree(source);
    let compiled = bytecode(source);
    assert_eq!(
        walked.to_string(),
        compiled.to_string(),
        "the two engines disagree:\n{source}"
    );
    walked
}

/// Asserts `source` is refused on both engines, mentioning `needle`.
#[track_caller]
fn refused(source: &str, needle: &str) {
    let walked =
        run_source_value(source).expect_err(&format!("the tree-walker accepted:\n{source}"));
    assert!(
        walked.to_string().contains(needle),
        "the refusal does not mention '{needle}':\n{source}\n--- {walked}"
    );

    let chunk = compile_source(source).expect("the failing program should compile");
    let mut vm = BytecodeVm::new();
    let compiled = vm
        .run(&chunk)
        .expect_err(&format!("the bytecode VM accepted:\n{source}"));
    assert!(
        compiled.to_string().contains(needle),
        "the bytecode refusal does not mention '{needle}':\n{source}\n--- {compiled}"
    );
}

#[test]
fn tui_frame_renders_a_box() {
    let value = both(r#"tui.frame("Hi", 8, 4)"#);
    assert_eq!(value.to_string(), "+------+\n|  Hi  |\n|      |\n+------+");

    // A two-row frame has no interior line for a title, and still closes.
    assert_eq!(
        both(r#"tui.frame("ignored", 3, 2)"#).to_string(),
        "+-+\n+-+"
    );
    // A one-column interior centres a one-character title exactly.
    assert_eq!(both(r#"tui.frame("T", 3, 3)"#).to_string(), "+-+\n|T|\n+-+");
}

#[test]
fn tui_hsplit_and_vsplit_compose_frames() {
    let side_by_side = both(r#"tui.hsplit(tui.frame("L", 4, 3), tui.frame("R", 4, 3), 1)"#);
    assert_eq!(side_by_side.to_string(), "+--+ +--+\n|L | |R |\n+--+ +--+");

    let stacked = both(r#"tui.vsplit("top", "bottom")"#);
    assert_eq!(stacked.to_string(), "top\nbottom");
}

#[test]
fn tui_gauge_covers_zero_half_and_full() {
    assert_eq!(both("tui.gauge(0, 10)").to_string(), "[----------] 0%");
    assert_eq!(both("tui.gauge(0.5, 10)").to_string(), "[#####-----] 50%");
    assert_eq!(both("tui.gauge(1, 10)").to_string(), "[##########] 100%");
    // The singleton boundary: a one-cell gauge still fills or empties.
    assert_eq!(both("tui.gauge(0.5, 1)").to_string(), "[#] 50%");
}

#[test]
fn tui_list_marks_the_selected_option() {
    let rendered = both(r#"tui.list(["a", "b", "c"], 1)"#);
    assert_eq!(rendered.to_string(), "  a\n> b\n  c");

    // The first and last indices are the boundaries the marker has to reach.
    assert_eq!(both(r#"tui.list(["a", "b"], 0)"#).to_string(), "> a\n  b");
    assert_eq!(both(r#"tui.list(["a", "b"], 1)"#).to_string(), "  a\n> b");
}

#[test]
fn tui_select_wraps_and_leaves_unknown_keys_alone() {
    assert_eq!(
        both(r#"tui.select(["a", "b", "c"], 0, "up")"#).to_string(),
        "2"
    );
    assert_eq!(
        both(r#"tui.select(["a", "b", "c"], 2, "down")"#).to_string(),
        "0"
    );
    assert_eq!(
        both(r#"tui.select(["a", "b", "c"], 1, "home")"#).to_string(),
        "0"
    );
    assert_eq!(
        both(r#"tui.select(["a", "b", "c"], 1, "end")"#).to_string(),
        "2"
    );
    assert_eq!(
        both(r#"tui.select(["a", "b", "c"], 1, "x")"#).to_string(),
        "1"
    );
    assert_eq!(both(r#"tui.select(["only"], 0, "down")"#).to_string(), "0");

    // The documented k/j aliases navigate, including uppercase keys.
    assert_eq!(
        both(r#"tui.select(["a", "b", "c"], 1, "k")"#).to_string(),
        "0"
    );
    assert_eq!(
        both(r#"tui.select(["a", "b", "c"], 1, "j")"#).to_string(),
        "2"
    );
    assert_eq!(
        both(r#"tui.select(["a", "b", "c"], 1, "K")"#).to_string(),
        "0"
    );
    assert_eq!(
        both(r#"tui.select(["a", "b", "c"], 1, "J")"#).to_string(),
        "2"
    );

    // Keys the spec does not name leave the index alone.
    assert_eq!(
        both(r#"tui.select(["a", "b", "c"], 1, "left")"#).to_string(),
        "1"
    );
    assert_eq!(
        both(r#"tui.select(["a", "b", "c"], 1, "right")"#).to_string(),
        "1"
    );
}

#[test]
fn tui_poll_key_is_empty_when_there_are_no_events() {
    assert_eq!(both("tui.poll_key([])").to_string(), "nothing");
    assert_eq!(both(r#"tui.poll_key(["a", "b"])"#).to_string(), "a");
    assert_eq!(both(r#"tui.poll_key(["→"])"#).to_string(), "→");
}

#[test]
fn edge_tui_frame_refuses_negative_fractional_and_tiny_dimensions() {
    refused(r#"tui.frame("x", -1, 3)"#, "tui.frame");
    refused(r#"tui.frame("x", 2.5, 3)"#, "whole number");
    refused(r#"tui.frame("x", 1, 3)"#, "at least 2");
    refused(r#"tui.frame("x", 4, 1)"#, "at least 2");
    refused(r#"tui.frame(1, 4, 3)"#, "text at argument 1");
    refused(
        r#"tui.frame("a
b", 10, 4)"#,
        "one-line title",
    );
    refused(r#"tui.frame("a\rb", 10, 4)"#, "one-line title");
}

#[test]
fn edge_tui_frame_refuses_dimensions_beyond_the_resource_ceiling() {
    refused(r#"tui.frame("x", 5000, 3)"#, "no greater than");
    refused(r#"tui.frame("x", 3, 5000)"#, "no greater than");
}

#[test]
fn edge_tui_gauge_refuses_out_of_range_ratios() {
    refused("tui.gauge(-0.1, 5)", "between 0 and 1");
    refused("tui.gauge(1.5, 5)", "between 0 and 1");
    refused("tui.gauge(0.5, 0)", "at least 1");
    refused("tui.gauge(0.5, 5000)", "no greater than");
    refused(r#"tui.gauge("half", 5)"#, "number");
}

#[test]
fn edge_tui_list_refuses_empty_options_and_out_of_range_selection() {
    refused("tui.list([], 0)", "at least one option");
    refused(r#"tui.list(["a", "b"], 2)"#, "out of range");
    refused(r#"tui.list(["a", "b"], -1)"#, "non-negative");
    refused("tui.list([1, 2], 0)", "text options");
    refused(
        r#"tui.list(["a
b"], 0)"#,
        "one-line options",
    );
    refused(r#"tui.list(["a\rb"], 0)"#, "one-line options");
}

#[test]
fn edge_tui_select_refuses_empty_options_and_bad_keys() {
    refused(r#"tui.select([], 0, "up")"#, "at least one option");
    refused(r#"tui.select(["a"], 1, "up")"#, "out of range");
    refused(r#"tui.select(["a"], 0, 1)"#, "text at argument 3");
    refused(r#"tui.select([1, 2], 0, "down")"#, "text options");
    refused(r#"tui.select(["a\rb"], 0, "down")"#, "one-line options");
}

#[test]
fn edge_tui_hsplit_refuses_a_negative_gap_and_pads_short_blocks() {
    refused(r#"tui.hsplit("a", "b", -1)"#, "non-negative");
    refused(r#"tui.hsplit("a", "b", 1.5)"#, "whole number");
    refused(r#"tui.hsplit("a", "b", 5000)"#, "no greater than");
    refused(r#"tui.hsplit(1, "b", 0)"#, "text at argument 1");
    refused(r#"tui.hsplit("a", 1, 0)"#, "text at argument 2");

    // A shorter left block is padded so the right column still lines up.
    assert_eq!(both(r#"tui.hsplit("a", "bb", 0)"#).to_string(), "abb");
    // A one-line block aligned against a multi-line block is padded on each
    // short row too, so the right column stays in line.
    assert_eq!(
        both(
            r#"tui.hsplit("aa
b", "c", 0)"#
        )
        .to_string(),
        "aac\nb  "
    );
}

#[test]
fn edge_tui_vsplit_refuses_non_text_blocks() {
    refused(r#"tui.vsplit(1, "b")"#, "text at argument 1");
    refused(r#"tui.vsplit("a", 1)"#, "text at argument 2");
}

#[test]
fn edge_tui_vsplit_refuses_rendering_past_the_output_ceiling() {
    // Both blocks contribute their whole length to the answer, so two blocks
    // just over 2 MiB each ask for an output past the 4 MiB ceiling.
    let top = "x".repeat(2 * 1024 * 1024);
    let bottom = "y".repeat(2 * 1024 * 1024);
    let source = format!(r#"tui.vsplit("{top}", "{bottom}")"#);
    refused(&source, "no greater than");
}

#[test]
fn edge_tui_poll_key_refuses_a_non_list_and_a_non_text_event() {
    refused(r#"tui.poll_key("a")"#, "list");
    refused("tui.poll_key([1])", "text key events");
    refused(r#"tui.poll_key(["a", 1])"#, "text key events");
}

#[test]
fn edge_tui_list_and_select_accept_an_index_past_the_dimension_ceiling() {
    let rendered = both(
        r#"set xs to []
for each i from 0 to 1025
    set xs to push(xs, to_text(i))
end
tui.list(xs, 1025)"#,
    )
    .to_string();
    assert_eq!(rendered.lines().count(), 1026);
    assert_eq!(rendered.lines().next(), Some("  0"));
    assert_eq!(rendered.lines().last(), Some("> 1025"));

    assert_eq!(
        both(
            r#"set xs to []
for each i from 0 to 1025
    set xs to push(xs, to_text(i))
end
tui.select(xs, 1025, "down")"#,
        )
        .to_string(),
        "0"
    );
}

#[test]
fn edge_tui_hsplit_refuses_rendering_past_the_output_ceiling() {
    // A single long line beside many short lines is the classic blow-up: the
    // row count multiplies the widest line, so these few kilobytes of input ask
    // for megabytes of output.
    let long_line = "x".repeat(3000);
    let many_lines = vec!["y"; 2000].join("\n");
    let source = format!(r#"tui.hsplit("{long_line}", "{many_lines}", 0)"#);
    refused(&source, "no greater than");
}

#[test]
fn edge_tui_truncates_a_unicode_title_by_display_columns() {
    // Three characters into a two-column interior: the first two are kept, and
    // no multi-byte character is split.
    assert_eq!(
        both(r#"tui.frame("aé😀", 4, 3)"#).to_string(),
        "+--+\n|aé|\n+--+"
    );
}

#[test]
fn tui_frame_counts_double_width_glyphs_as_two_columns() {
    // Each CJK glyph occupies two terminal columns, so a four-column interior
    // holds exactly two of them and the border stays aligned.
    assert_eq!(
        both(r#"tui.frame("你好", 6, 3)"#).to_string(),
        "+----+\n|你好|\n+----+"
    );
    // A wider title is truncated at the column boundary, dropping the glyph
    // that would overrun the interior rather than splitting the row.
    assert_eq!(
        both(r#"tui.frame("你好世界", 6, 3)"#).to_string(),
        "+----+\n|你好|\n+----+"
    );
}
