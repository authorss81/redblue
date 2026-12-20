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
//! The argument grammar matches `list of`: each argument is read in argument
//! position, so `stack of number or nothing` stays a union of `stack of number`
//! and `nothing` — an optional stack — rather than an argument union. `and`
//! therefore binds to the outermost generic: `pair of stack of number and text`
//! is a pair of a stack of number and the text, and a nested instantiation that
//! needs its own `and` list or union is grouped in parentheses:
//! `pair of (stack of number and text) and text`.

use redblue::lexer::Lexer;
use redblue::parser::{parse, TypeExpr};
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

/// The type expressions a program's annotations name, in the order they were
/// written.
///
/// The parsed tree rather than a rendered spelling: `TypeExpr::describe` cannot
/// tell `pair of stack of number and text` from
/// `pair of (stack of number and text)`, so an arity assertion has to read the
/// tree itself.
fn annotation_types(source: &str) -> Vec<TypeExpr> {
    let tokens = Lexer::tokenize(source).expect("the program must lex");
    let ast = parse(tokens).expect("the program must parse");
    ast.annotations
        .into_iter()
        .map(|annotation| annotation.ty)
        .collect()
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

/// A generic instantiation is checked by name, not only by arity and
/// arguments: a `queue of number` is not a `stack of number` even though the
/// names are different while both use the same arity and argument type.
#[test]
fn edge_a_generic_name_mismatch_is_rejected() {
    expect_analyzer_mismatch(
        "to consume(s : queue of number)\n    \
             set t : stack of number to s\n\
         end\n",
        "stack of number",
        "queue of number",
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

/// A generic instantiation is nominal: no concrete runtime value inhabits it,
/// so a list literal, a number literal or a text literal cannot be stored in a
/// `stack of number`. An unannotated expression is the gradual unknown and
/// stays accepted silently.
#[test]
fn edge_a_concrete_value_does_not_inhabit_a_generic_instantiation() {
    expect_analyzer_mismatch(
        "set s : stack of number to [1, 2]\n",
        "stack of number",
        "list of number",
    );
    expect_analyzer_mismatch(
        "set s : stack of number to 1\n",
        "stack of number",
        "number",
    );
    expect_analyzer_mismatch(
        "set s : stack of number to \"text\"\n",
        "stack of number",
        "text",
    );
    expect_accepted("set s : stack of number to make_stack()\n");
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

/// `record` and `function` are not generic constructors: `record of number`
/// and `function of number` are still refused at the type position rather than
/// read as instantiations.
#[test]
fn edge_record_and_function_of_are_still_refused_as_types() {
    for source in [
        "set x : record of number to 1\n",
        "set x : function of number to 1\n",
    ] {
        let error = expect_error(source);
        assert!(
            matches!(error, Error::Parser(..)),
            "a refused record/function type must be a ParserError, got: {:?}",
            error
        );
        assert!(
            error.span().is_some(),
            "the refusal must carry a position, got: {}",
            error
        );
        assert!(
            error.to_string().contains("Expected a type after ':'"),
            "the refusal must report the missing type form, got: {}",
            error
        );
    }
}

/// A trailing `and` in a generic argument list names no argument type, so the
/// parser refuses it with a position rather than accepting a partial list.
#[test]
fn edge_a_generic_with_a_trailing_and_is_rejected() {
    let error = expect_error("set x : stack of number and to 1\n");
    assert!(
        matches!(error, Error::Parser(..)),
        "a generic with a trailing `and` must be a ParserError, got: {:?}",
        error
    );
    assert!(
        error.span().is_some(),
        "the refusal must carry a position, got: {}",
        error
    );
}

/// `list` is the built-in list type, not a generic name: it takes exactly one
/// element type, so `list of number and text` is refused at `and`.
#[test]
fn edge_list_is_not_read_as_a_generic_name() {
    let error = expect_error("set x : list of number and text to 1\n");
    assert!(
        matches!(error, Error::Parser(..)),
        "a two-argument `list of` must be a ParserError, got: {:?}",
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

/// `and` binds to the outermost generic, so a nested instantiation cannot
/// swallow a sibling argument. The tree is asserted, not the rendered spelling:
/// both readings describe as `pair of stack of number and text`, so only the
/// structure tells them apart.
#[test]
fn edge_and_binds_to_the_outermost_generic() {
    let types = annotation_types("set x : pair of stack of number and text to 1\n");
    assert_eq!(
        types,
        vec![TypeExpr::Generic(
            "pair".to_string(),
            vec![
                TypeExpr::Generic("stack".to_string(), vec![TypeExpr::Number]),
                TypeExpr::Text,
            ]
        )],
        "`pair of stack of number and text` must be a two-argument pair of a \
         one-argument stack of number and the text, got {:?}",
        types
    );
}

/// A nested instantiation in the middle of an argument list keeps the arguments
/// on both sides: `triple of number and stack of text and yes/no` is a
/// three-argument triple, not a triple of a number and a two-argument stack.
#[test]
fn edge_a_nested_generic_keeps_the_siblings_on_both_sides() {
    let types = annotation_types("set x : triple of number and stack of text and yes/no to 1\n");
    assert_eq!(
        types,
        vec![TypeExpr::Generic(
            "triple".to_string(),
            vec![
                TypeExpr::Number,
                TypeExpr::Generic("stack".to_string(), vec![TypeExpr::Text]),
                TypeExpr::Boolean,
            ]
        )],
        "a nested generic in the middle of a list must keep its siblings, got {:?}",
        types
    );
}

/// Parentheses group a wider type back into one argument, which is the only way
/// to write a nested instantiation that needs its own `and` list.
#[test]
fn edge_parentheses_group_a_nested_generic_argument() {
    let types = annotation_types("set x : pair of (stack of number and text) and yes/no to 1\n");
    assert_eq!(
        types,
        vec![TypeExpr::Generic(
            "pair".to_string(),
            vec![
                TypeExpr::Generic("stack".to_string(), vec![TypeExpr::Number, TypeExpr::Text]),
                TypeExpr::Boolean,
            ]
        )],
        "a grouped instantiation must be one two-argument argument, got {:?}",
        types
    );
}

/// `list of` reads its element in the same position as a generic argument, so
/// the `and` after it still belongs to the enclosing generic.
#[test]
fn edge_a_list_argument_takes_one_element_and_keeps_the_sibling() {
    let types = annotation_types("set x : pair of list of stack of number and text to 1\n");
    assert_eq!(
        types,
        vec![TypeExpr::Generic(
            "pair".to_string(),
            vec![
                TypeExpr::List(Box::new(TypeExpr::Generic(
                    "stack".to_string(),
                    vec![TypeExpr::Number]
                ))),
                TypeExpr::Text,
            ]
        )],
        "a list argument must take one element and keep the sibling argument, got {:?}",
        types
    );
}

/// Describing a parsed annotation and re-parsing the description gives the same
/// tree back, so the formatter's parentheses are exactly the ones the reading
/// rule needs and no more.
#[test]
fn edge_a_described_generic_reparses_to_the_same_tree() {
    for source in [
        "set x : stack of number to 1\n",
        "set x : pair of stack of number and text to 1\n",
        "set x : pair of (stack of number and text) and yes/no to 1\n",
        "set x : pair of list of stack of number and text to 1\n",
        "set x : stack of (number or text) to 1\n",
        "set x : list of (number or text) to 1\n",
        "set x : tree of stack of number or nothing to 1\n",
        "set x : (number or text) or yes/no to 1\n",
        "set x : stack of ((number or text) or yes/no) to 1\n",
    ] {
        let types = annotation_types(source);
        let described = types[0].describe();
        let reparsed = annotation_types(&format!("set x : {} to 1\n", described));
        assert_eq!(
            reparsed, types,
            "describing {:?} as `{}` and re-parsing it must give the same tree, got {:?}",
            types[0], described, reparsed
        );
    }
}

/// A generic instantiation as the element of a top-level `list of` keeps its
/// own `and` arguments, and its description re-parses to the same tree.
#[test]
fn edge_a_generic_list_element_keeps_its_arguments_and_reparses() {
    let types = annotation_types("set x : list of stack of number and text to 1\n");
    assert_eq!(
        types,
        vec![TypeExpr::List(Box::new(TypeExpr::Generic(
            "stack".to_string(),
            vec![TypeExpr::Number, TypeExpr::Text],
        )))],
        "a generic list element must keep both arguments, got {:?}",
        types
    );
    let described = types[0].describe();
    assert_eq!(described, "list of stack of number and text");
    let reparsed = annotation_types(&format!("set x : {} to 1\n", described));
    assert_eq!(
        reparsed, types,
        "describing `{}` and re-parsing it must give the same tree, got {:?}",
        described, reparsed
    );
}

/// An unclosed parenthesis is refused at the token where `)` was required,
/// rather than read as the rest of the annotation.
#[test]
fn edge_an_unclosed_grouped_type_is_rejected() {
    let error = expect_error("set x : pair of (stack of number to 1\n");
    assert!(
        matches!(error, Error::Parser(..)),
        "an unclosed grouped type must be a ParserError, got: {:?}",
        error
    );
    assert!(
        error.span().is_some(),
        "the refusal must carry a position, got: {}",
        error
    );
    assert!(
        error.to_string().contains("Expected ')'"),
        "the refusal must ask for the closing parenthesis, got: {}",
        error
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

/// Three arguments are checked at every position, not only the first two: a
/// contradiction in the last argument is still reported, and the matching
/// instantiation stays silent.
#[test]
fn edge_generic_three_arguments_check_every_position() {
    expect_accepted(
        "to consume(t : triple of number and text and yes/no)\n    \
             set u : triple of number and text and yes/no to t\n    \
             say u\n\
         end\n",
    );
    expect_analyzer_mismatch(
        "to consume(t : triple of number and text and nothing)\n    \
             set u : triple of number and text and yes/no to t\n\
         end\n",
        "triple of number and text and yes/no",
        "triple of number and text and nothing",
    );
}

/// Arity is checked recursively inside a grouped nested instantiation: the
/// outer `tree` agrees, but its inner `pair` takes one argument where two were
/// declared.
#[test]
fn edge_generic_nested_arity_mismatch_is_rejected() {
    expect_analyzer_mismatch(
        "to consume(t : tree of pair of number)\n    \
             set u : tree of (pair of number and text) to t\n\
         end\n",
        "tree of (pair of number and text)",
        "tree of pair of number",
    );
}

/// The two readings of a nested instantiation are different types, and the
/// ungrouped spelling is the one where `and` binds to the outermost generic:
/// `tree of pair of number and text` is a two-argument `tree`, so it is not the
/// one-argument `tree of pair of number` either.
#[test]
fn edge_an_ungrouped_nested_generic_is_an_outer_argument() {
    expect_analyzer_mismatch(
        "to consume(t : tree of pair of number)\n    \
             set u : tree of pair of number and text to t\n\
         end\n",
        "tree of pair of number and text",
        "tree of pair of number",
    );
}

/// The gradual unknown and `nothing` inside a generic argument follow the same
/// relation as at the top level: `anything` converts both ways, while `nothing`
/// does not stand in for `number`.
#[test]
fn edge_a_generic_argument_may_be_anything_but_not_nothing() {
    expect_accepted(
        "to consume(s : stack of anything)\n    \
             set t : stack of number to s\n    \
             say t\n\
         end\n",
    );
    expect_accepted(
        "to consume(s : stack of number)\n    \
             set t : stack of anything to s\n    \
             say t\n\
         end\n",
    );
    expect_analyzer_mismatch(
        "to consume(s : stack of number)\n    \
             set t : stack of nothing to s\n\
         end\n",
        "stack of nothing",
        "stack of number",
    );
}

/// A generic annotation works on every host an annotation is allowed on: a
/// constant, an object field and a function return. Matching defaults pass and a
/// contradictory value is an `AnalyzerError` on each of the three hosts, not
/// only on the field.
#[test]
fn edge_a_generic_contract_is_checked_on_constant_field_and_return() {
    expect_accepted(
        "constant EMPTY : stack of number or nothing to nothing\n\
         object Box\n    has items : stack of number or nothing default nothing\n    \
             to clear()\n        set items to nothing\n    end\nend\n\
         to make(flag : yes/no) : stack of number or nothing\n    \
             if flag then\n        give back nothing\n    end\n    \
             give back nothing\nend\n\
         say EMPTY\nsay Box.items\nsay make(yes)\n",
    );
    // The constant host: the declared instantiation is a `stack of number` and
    // the default is text.
    expect_analyzer_mismatch(
        "constant C : stack of number to \"no\"\n",
        "stack of number",
        "text",
    );
    // The field host: the declared instantiation is optional, and a text
    // default is not one of its members.
    let error = expect_error(
        "object Box\n    has items : stack of number or nothing default \"no\"\nend\n",
    );
    assert!(
        matches!(error, Error::Analyzer(..)),
        "a contradictory generic field default must be an AnalyzerError, got: {:?}",
        error
    );
    assert!(
        error.span().is_some(),
        "the field contradiction must carry a position, got: {}",
        error
    );
    let message = error.to_string();
    assert!(
        message.contains("stack of number or nothing") && message.contains("text"),
        "the field contradiction must name both types, got: {}",
        message
    );
    // The return host: `give back` a text from a function declared to give back
    // a stack.
    expect_analyzer_mismatch(
        "to make() : stack of number\n    give back \"no\"\nend\n",
        "stack of number",
        "text",
    );
}

/// The failure channel is a `Result`: a mismatched generic argument makes
/// `analyze` return `Err`, which a caller can inspect without unwinding.
#[test]
fn edge_a_generic_argument_mismatch_is_an_error_result() {
    let tokens = Lexer::tokenize(
        "to consume(s : stack of text)\n    \
             set t : stack of number to s\n    \
             say t\n\
         end\n",
    )
    .expect("the program must lex");
    let ast = parse(tokens).expect("the program must parse");
    let checked = redblue::analyzer::analyze(&ast);
    assert!(
        checked.is_err(),
        "a mismatched generic argument must be an error result, got: {checked:?}"
    );
}
