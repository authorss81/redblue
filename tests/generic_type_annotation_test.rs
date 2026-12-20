//! Parametric generic type expressions in gradual annotations:
//! `stack of number`, `pair of text and number`, `tree of stack of number`.
//!
//! A generic instantiation names a type the program chose and the argument
//! types it was instantiated with. The analyzer checks the relation the same
//! way it checks `list of <type>`: the names must agree, the arities must
//! agree, and every argument must itself be admitted. A mismatch is an
//! `Error::Analyzer` carrying a span and naming both the declared and the
//! actual type, so a program that writes no generic annotation keeps the
//! dynamic behaviour it always had.
//!
//! The argument grammar matches `list of`: each argument is a primary type, and
//! `and` separates them, so `stack of number or nothing` stays a union of
//! `stack of number` and `nothing` — an optional stack — rather than an
//! argument union.

use redblue::lexer::Lexer;
use redblue::parser::parse;
use redblue::Error;

/// Runs a program through the front end — lex, parse, analyze — and returns the
/// failure it produced, or `None` when it would have run.
fn front_end_error(source: &str) -> Option<Error> {
    let tokens = match Lexer::tokenize(source) {
        Ok(tokens) => tokens,
        Err(error) => return Some(error),
    };
    let ast = match parse(tokens) {
        Ok(ast) => ast,
        Err(error) => return Some(error),
    };
    redblue::analyzer::analyze(&ast).err()
}

/// The failure `source` produced, or a panic saying it was accepted.
#[track_caller]
fn expect_error(source: &str) -> Error {
    front_end_error(source).unwrap_or_else(|| {
        panic!(
            "the front end accepted a program the generic annotations must refuse:\n{}",
            source
        )
    })
}

/// Asserts the program is accepted by the whole front end, and says what the
/// analyzer reported when it was not.
#[track_caller]
fn expect_accepted(source: &str) {
    if let Some(error) = front_end_error(source) {
        panic!(
            "the front end refused a program whose generic annotations agree:\n{}\n{}",
            source, error
        );
    }
}

/// Asserts the failure is an `AnalyzerError` that carries a position, names
/// both spellings, and mentions `what`.
#[track_caller]
fn expect_analyzer_mismatch(source: &str, declared: &str, actual: &str) {
    let error = expect_error(source);
    assert!(
        matches!(error, Error::Analyzer(..)),
        "a generic mismatch must be an AnalyzerError, got: {:?}",
        error
    );
    assert!(
        error.span().is_some(),
        "the mismatch must carry a position, got: {}",
        error
    );
    let message = error.to_string();
    assert!(
        message.contains(declared) && message.contains(actual),
        "the message must name the declared type '{}' and the actual type '{}', got: {}",
        declared,
        actual,
        message
    );
}

// ---------------------------------------------------------------------------
// A matching instantiation is accepted
// ---------------------------------------------------------------------------

/// A parameter instantiated with `stack of number` may be stored in another
/// `stack of number`. The generic arguments agree, so the walk is silent.
#[test]
fn a_matching_generic_instantiation_passes() {
    expect_accepted(
        "to consume(s : stack of number)\n    \
             set t : stack of number to s\n    \
             say t\n\
         end\n",
    );
}

/// Two arguments agree pairwise: `pair of text and number` is admitted where
/// `pair of text and number` is declared.
#[test]
fn a_multi_argument_generic_instantiation_passes() {
    expect_accepted(
        "to consume(p : pair of text and number)\n    \
             set q : pair of text and number to p\n    \
             say q\n\
         end\n",
    );
}

// ---------------------------------------------------------------------------
// A mismatched instantiation is refused
// ---------------------------------------------------------------------------

/// `stack of text` is not a `stack of number`: the analyzer reports the
/// contradiction at the colon that declared the type.
#[test]
fn a_mismatched_generic_argument_is_rejected() {
    expect_analyzer_mismatch(
        "to consume(s : stack of text)\n    \
             set t : stack of number to s\n\
         end\n",
        "stack of number",
        "stack of text",
    );
}

/// A generic instantiation is not a plain type: `stack of number` cannot be
/// stored in a `number`.
#[test]
fn edge_a_generic_is_not_admitted_as_its_element_type() {
    expect_analyzer_mismatch(
        "to consume(s : stack of number)\n    \
             set t : number to s\n\
         end\n",
        "number",
        "stack of number",
    );
}

/// The same generic name written with a different number of arguments is a
/// contradiction, not a silent acceptance: `pair of number` has one argument
/// and `pair of number and text` has two.
#[test]
fn edge_generic_arity_mismatch_is_rejected() {
    expect_analyzer_mismatch(
        "to consume(p : pair of number)\n    \
             set q : pair of number and text to p\n\
         end\n",
        "pair of number and text",
        "pair of number",
    );
}

/// Nesting is checked all the way down: the outer `tree` agrees, but the inner
/// `stack` argument is `text` where `number` is declared.
#[test]
fn edge_nested_generic_mismatch_is_rejected() {
    expect_analyzer_mismatch(
        "to consume(t : tree of stack of text)\n    \
             set u : tree of stack of number to t\n\
         end\n",
        "tree of stack of number",
        "tree of stack of text",
    );
}

/// A matching nested instantiation stays silent.
#[test]
fn edge_nested_generic_instantiation_passes() {
    expect_accepted(
        "to consume(t : tree of stack of number)\n    \
             set u : tree of stack of number to t\n    \
             say u\n\
         end\n",
    );
}

// ---------------------------------------------------------------------------
// Malformed generic annotations are refused with a position
// ---------------------------------------------------------------------------

/// `stack of` names no argument type, so the parser refuses it at the token
/// where a type was required.
#[test]
fn edge_a_generic_without_an_argument_is_rejected() {
    let error = expect_error("set x : stack of to 1\n");
    assert!(
        matches!(error, Error::Parser(..)),
        "a generic with no argument must be a ParserError, got: {:?}",
        error
    );
    assert!(
        error.span().is_some(),
        "the refusal must carry a position, got: {}",
        error
    );
}

/// A bare name that is not a type is still refused: implementing generics must
/// not turn every unknown word into a type.
#[test]
fn edge_an_unknown_type_name_is_still_refused() {
    let error = expect_error("set x : banana to 1\n");
    assert!(
        matches!(error, Error::Parser(..)),
        "an unknown type name must be a ParserError, got: {:?}",
        error
    );
    assert!(
        error.span().is_some(),
        "the refusal must carry a position, got: {}",
        error
    );
}

/// A generic annotation survives a format round trip: the formatter writes the
/// instantiation back in the spelling the parser reads, nested arguments and
/// all, so formatting a program twice is a fixed point.
#[test]
fn a_generic_annotation_round_trips_through_the_formatter() {
    let source = "to consume(s : stack of number)\n    \
                      set t : pair of stack of number and text to s\n\
                  end\n";
    let once = redblue::formatter::format(source).expect("the generic annotation must format");
    assert!(
        once.contains("stack of number"),
        "the formatted output must keep the generic spelling, got:\n{}",
        once
    );
    assert!(
        once.contains("pair of stack of number and text"),
        "the formatted output must keep both arguments, got:\n{}",
        once
    );
    let twice =
        redblue::formatter::format(&once).expect("the formatted generic annotation must re-parse");
    assert_eq!(
        once, twice,
        "formatting a generic annotation twice must be a fixed point"
    );
}

/// A generic name is an ordinary identifier, so a non-ASCII name reads the
/// same way and checks the same way as an ASCII one.
#[test]
fn edge_a_unicode_generic_name_is_checked() {
    expect_accepted(
        "to consume(s : 堆栈 of number)\n    \
             set t : 堆栈 of number to s\n    \
             say t\n\
         end\n",
    );
    expect_analyzer_mismatch(
        "to consume(s : 堆栈 of text)\n    \
             set t : 堆栈 of number to s\n\
         end\n",
        "堆栈 of number",
        "堆栈 of text",
    );
}

/// A generic annotation nested past the nesting budget is refused by the
/// parser's guard with a position rather than overflowing the stack.
#[test]
fn edge_a_deeply_nested_generic_annotation_is_reported_not_overflowed() {
    let ty = "stack of ".repeat(5000) + "number";
    let source = format!("set x : {ty} to 1\n");
    let error = expect_error(&source);
    let rendered = error.to_string();
    assert!(
        rendered.contains("Type annotation nests"),
        "a deeply nested generic type must be refused by the nesting guard, got: {rendered}"
    );
    assert!(
        error.span().is_some(),
        "the nesting refusal must carry a position, got: {error}"
    );
}

/// The union spelling still surrounds a generic: `stack of number or nothing`
/// is an optional stack, so `nothing` and a `stack of number` are both admitted
/// while a `stack of text` is not.
#[test]
fn edge_a_generic_in_a_union_stays_an_optional_value() {
    expect_accepted(
        "to consume(s : stack of number or nothing)\n    \
             set t : stack of number or nothing to s\n    \
             set u : stack of number or nothing to nothing\n    \
             say t\n    \
             say u\n\
         end\n",
    );
    expect_analyzer_mismatch(
        "to consume(s : stack of text or nothing)\n    \
             set t : stack of number or nothing to s\n\
         end\n",
        "stack of number or nothing",
        "stack of text",
    );
}
