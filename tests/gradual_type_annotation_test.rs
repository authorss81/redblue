//! Gradual type annotations: the optional `: <type>` a binding, a constant, a
//! parameter, a field or a return may carry.
//!
//! The annotation is opt-in. A program that writes none keeps the dynamic
//! behaviour it always had, and a value whose static type is unknown — the
//! result of a call, of a record lookup, of an unannotated name — is accepted
//! wherever an annotation is checked. That is what "gradual" means here: an
//! annotation narrows a name the analyzer can see, and silence stays silent.
//!
//! Every rejection is an `Error::Analyzer` carrying a span, and the message
//! names the name, the declared type and the type that contradicts it.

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
            "the front end accepted a program the annotations must refuse:\n{}",
            source
        )
    })
}

/// Runs a program through the whole pipeline and returns what it printed.
fn run(source: &str) -> Vec<String> {
    let tokens = Lexer::tokenize(source).expect("the program should lex");
    let ast = parse(tokens).expect("the program should parse");
    redblue::analyzer::analyze(&ast).expect("the program should analyze");
    let (mut vm, result) = redblue::run_isolated(&ast);
    result.expect("the program should run");
    vm.take_output()
}

// ---------------------------------------------------------------------------
// The finding: a contradiction is reported by the analyzer with a span
// ---------------------------------------------------------------------------

/// A binding annotated `number` may not be given a value the analyzer can see is
/// text. The analyzer reports the contradiction, names both types and points at
/// the colon that declared the type.
#[test]
fn annotated_binding_with_a_contradicting_value_is_rejected() {
    let error = expect_error("set x : number to \"hello\"\nsay x\n");
    let rendered = error.to_string();

    assert!(
        matches!(error, Error::Analyzer(_, _)),
        "a contradiction against a declared type is the analyzer's to report, got: {}",
        rendered
    );
    assert!(
        rendered.contains("'x'") && rendered.contains("number") && rendered.contains("text"),
        "the message must name the binding, the declared type and the value's type, got: {}",
        rendered
    );
    let span = error.span().expect("a contradiction must carry a position");
    assert_eq!(
        (span.line, span.column),
        (1, 7),
        "the contradiction must point at the colon that declared the type, got: {rendered}"
    );
}

/// Re-binding a name that an annotation typed is checked too, and the position
/// points at the later assignment statement.
#[test]
fn edge_a_reassignment_to_a_declared_binding_is_checked() {
    assert!(front_end_error("set x : number to 1\nset x to 2\nsay x\n").is_none());

    let error = expect_error("set x : number to 1\nset x to \"no\"\nsay x\n");
    let rendered = error.to_string();
    assert!(
        matches!(error, Error::Analyzer(_, _)),
        "an assignment contradicting the declaration is an analyzer error, got: {rendered}"
    );
    assert!(
        rendered.contains("'x'") && rendered.contains("number") && rendered.contains("text"),
        "the reassignment message must name both types, got: {rendered}"
    );
    let span = error.span().expect("a contradiction carries a position");
    assert_eq!((span.line, span.column), (2, 1));
}

/// A binder a loop or `catch` introduces shadows an outer annotation of the same
/// name: the body's `set` writes the binder, not the annotated outer name, so a
/// program the VM runs must not be refused. Outside the binder the annotation is
/// still enforced.
#[test]
fn edge_a_binder_shadows_an_outer_annotation() {
    let looped = "set x : number to 1\n\
        for each x in [\"a\"]\n    \
            set x to \"text\"\n\
        end\n\
        say x\n";
    assert!(
        front_end_error(looped).is_none(),
        "a loop binder shadows the outer annotation; the body writes the binder"
    );
    assert_eq!(
        run(looped),
        vec!["1"],
        "the loop body must write its own binder, leaving the outer x alone"
    );

    // The same program without the shadowing binder still checks the outer x.
    let error = expect_error(
        "set x : number to 1\n\
        for each y in [\"a\"]\n    \
            set x to \"text\"\n\
        end\n\
        say x\n",
    );
    assert!(
        matches!(error, Error::Analyzer(_, _)),
        "without a shadowing binder the outer annotation still applies, got: {error}"
    );

    // A `catch` binder shadows the same way.
    assert!(
        front_end_error(
            "set e : number to 1\n\
            try\n    \
                say \"ok\"\n\
            catch e\n    \
                set e to \"boom\"\n    \
                say e\n\
            end\n\
            say e\n"
        )
        .is_none(),
        "a catch binder shadows the outer annotation"
    );
}

// ---------------------------------------------------------------------------
// Union / optional annotations
// ---------------------------------------------------------------------------

/// `text or nothing` is how an optional value is spelled: each member is
/// accepted and a value outside the union is rejected.
#[test]
fn edge_union_and_optional_annotations_accept_each_member_and_reject_others() {
    for source in [
        "set maybe : text or nothing to \"hi\"\nsay maybe\n",
        "set empty : text to \"\"\nsay empty\n",
        "set zero : number to 0\nsay zero\n",
        "set maybe : text or nothing to nothing\nsay maybe\n",
        "set flag : number or text to 1\nsay flag\n",
        "set flag : number or text to \"x\"\nsay flag\n",
        "set xs : list of number or nothing to [1, 2]\nsay xs\n",
        "set xs : list of number or nothing to nothing\nsay xs\n",
        "to show(v : text or nothing)\n    give back v\nend\nsay show(\"hi\")\n",
        "to show(v : text or nothing)\n    give back v\nend\nsay show(nothing)\n",
    ] {
        assert!(
            front_end_error(source).is_none(),
            "an annotation union must accept each of its members:\n{}\ngot: {:?}",
            source,
            front_end_error(source).map(|e| e.to_string())
        );
    }

    for (source, declared, actual) in [
        (
            "set maybe : text or nothing to 1\n",
            "text or nothing",
            "number",
        ),
        (
            "set flag : number or text to yes\n",
            "number or text",
            "yes/no",
        ),
        (
            "set xs : list of number or nothing to [\"a\"]\n",
            "list of number or nothing",
            "list of text",
        ),
    ] {
        let error = expect_error(source);
        let rendered = error.to_string();
        assert!(
            matches!(error, Error::Analyzer(_, _)),
            "a value outside the union must be an analyzer error: {rendered}"
        );
        assert!(
            rendered.contains(declared) && rendered.contains(actual),
            "the union rejection must name `{declared}` and `{actual}`, got: {rendered}"
        );
        assert!(error.span().is_some());
    }
}

/// A value whose declared type is a union is admitted only where every member
/// is. `number or text` may be the text, so it cannot be stored in a `number` —
/// the analyzer can see the contradiction and must report it.
#[test]
fn edge_a_union_typed_value_is_not_admitted_by_a_narrower_declaration() {
    let error = expect_error(
        "set flag : number or text to \"x\"\n\
        set n : number to flag\n\
        say n\n",
    );
    let rendered = error.to_string();
    assert!(
        matches!(error, Error::Analyzer(_, _)),
        "a union-typed value in a narrower declaration is an analyzer error: {rendered}"
    );
    assert!(
        rendered.contains("'n'")
            && rendered.contains("number")
            && rendered.contains("number or text"),
        "the message must name the binding, the declared type and the union, got: {rendered}"
    );
    assert!(error.span().is_some());

    // Widening is fine: every member of the value's union fits the declaration.
    assert!(
        front_end_error(
            "set flag : number or text to \"x\"\n\
            set m : number or text to flag\n\
            say m\n"
        )
        .is_none(),
        "a union-typed value must still fit a declaration that admits every member"
    );
}

// ---------------------------------------------------------------------------
// Generic lists
// ---------------------------------------------------------------------------

/// `list of <type>` checks the element type recursively; an empty list and an
/// element of unknown type are accepted by the gradual rule.
#[test]
fn edge_generic_list_annotations_check_element_types() {
    for source in [
        "set xs : list of number to [1, 2, 3]\nsay xs\n",
        "set xs : list of number to []\nsay xs\n",
        "set xs : list of text to [\"a\", \"b\"]\nsay xs\n",
        "set xs : list of list of number to [[1, 2], [3]]\nsay xs\n",
        "set xs : list of anything to [1, \"a\", yes]\nsay xs\n",
        // Mixed concrete element types infer as unknown and are admitted.
        "set xs : list of number to [1, \"a\"]\nsay xs\n",
    ] {
        assert!(
            front_end_error(source).is_none(),
            "a list annotation must accept its admitted values:\n{}\ngot: {:?}",
            source,
            front_end_error(source).map(|e| e.to_string())
        );
    }

    for (source, declared, actual) in [
        (
            "set xs : list of number to [\"a\"]\n",
            "list of number",
            "list of text",
        ),
        (
            "set xs : list of text to [1]\n",
            "list of text",
            "list of number",
        ),
        (
            "set xs : list of list of number to [[\"a\"]]\n",
            "list of list of number",
            "list of list of text",
        ),
        ("set xs : list of number to 5\n", "list of number", "number"),
    ] {
        let error = expect_error(source);
        let rendered = error.to_string();
        assert!(
            matches!(error, Error::Analyzer(_, _)),
            "a contradicting list must be an analyzer error: {rendered}"
        );
        assert!(
            rendered.contains(declared) && rendered.contains(actual),
            "the list rejection must name `{declared}` and `{actual}`, got: {rendered}"
        );
        assert!(error.span().is_some());
    }
}

// ---------------------------------------------------------------------------
// Gradual unknown: silence is the default
// ---------------------------------------------------------------------------

/// An unannotated name, a call without a return annotation and a record lookup
/// all have unknown type, which is accepted wherever an annotation is checked;
/// `anything` accepts every value, while `nothing` is accepted only where it is
/// named.
#[test]
fn edge_gradual_unknown_coerces_without_a_false_diagnostic() {
    for source in [
        "set raw to \"hello\"\nset x : number to raw\nsay x\n",
        "to produce()\n    give back \"hello\"\nend\nset x : number to produce()\nsay x\n",
        "set r to {a: \"hello\"}\nset x : number to r.a\nsay x\n",
        "set xs to [1, 2]\nset x : number to xs[0]\nsay x\n",
        "set x : anything to \"text\"\nsay x\n",
        "set x : anything to 1\nsay x\n",
        "set x : anything to yes\nsay x\n",
        "set x : anything to nothing\nsay x\n",
        "to take(v : number)\n    give back v\nend\nset raw to \"hello\"\nsay take(raw)\n",
    ] {
        assert!(
            front_end_error(source).is_none(),
            "an annotation must stay silent about an unknown value:\n{}\ngot: {:?}",
            source,
            front_end_error(source).map(|e| e.to_string())
        );
    }

    // `nothing` is admitted only where the declaration names it.
    let error = expect_error("set x : number to nothing\n");
    let rendered = error.to_string();
    assert!(
        rendered.contains("number") && rendered.contains("nothing"),
        "`nothing` against `number` must name both types, got: {rendered}"
    );
}

/// A program with no annotations keeps the dynamic behaviour it always had.
#[test]
fn dynamic_programs_without_annotations_behave_identically() {
    let source = "to add(a, b)\n    give back a + b\nend\n\
         set x to add(2, 3)\n\
         say x\n\
         set x to \"re-bound\"\n\
         say x\n\
         say add(\"a\", \"b\")\n";
    assert_eq!(
        run(source),
        vec!["5", "re-bound", "ab"],
        "an unannotated name and function must keep their dynamic values"
    );
}

/// An annotation is erased static metadata: the runtime prints the same value
/// as the unannotated program.
#[test]
fn annotated_runtime_values_are_unchanged() {
    assert_eq!(
        run("set maybe : text or nothing to nothing\nsay maybe\n"),
        vec!["nothing"],
        "an optional annotation must not coerce the runtime value"
    );
    assert_eq!(
        run("set xs : list of number to [1, 2]\nsay xs\n"),
        run("set xs to [1, 2]\nsay xs\n"),
        "a list annotation must not change what the VM holds"
    );
}

/// Formatting keeps the annotations it wrote — dropping one would silently
/// stop the analyzer from checking the same program after a format.
#[test]
fn edge_formatter_preserves_annotations_and_their_checking() {
    let source = "to f(x : number) : number\n    give back x + 1\nend\n\
set y : number to 1\n\
constant C : text or nothing to nothing\n\
object P\n    has total : list of number default [1]\nend\n\
say f(y)\n";
    let once = redblue::formatter::format(source).expect("the annotated program should format");
    let twice = redblue::formatter::format(&once).expect("the formatted program should format");
    assert_eq!(
        once, twice,
        "formatting an annotated program must be idempotent"
    );
    assert!(
        front_end_error(&once).is_none(),
        "formatted program:\n{once}"
    );

    let bad = "set x : number to \"no\"\n";
    let formatted = redblue::formatter::format(bad).expect("the bad program should format");
    let error = expect_error(&formatted);
    assert!(
        matches!(error, Error::Analyzer(_, _)),
        "a formatted annotated program must still be checked, got: {error}"
    );
}

// ---------------------------------------------------------------------------
// Parameters and returns
// ---------------------------------------------------------------------------

/// A call passing a value whose inferred type contradicts the parameter's
/// annotation is rejected, naming the argument index, the function and both
/// types and pointing at the parameter's colon.
#[test]
fn edge_parameter_contradiction_names_the_argument_and_points_at_parameter() {
    let error =
        expect_error("to double(x : number)\n    give back x * 2\nend\nsay double(\"no\")\n");
    let rendered = error.to_string();
    assert!(
        matches!(error, Error::Analyzer(_, _)),
        "an argument contradiction is an analyzer error, got: {rendered}"
    );
    assert!(
        rendered.contains("Argument 1 of 'double'")
            && rendered.contains("number")
            && rendered.contains("text"),
        "the message must name the argument, function and types, got: {rendered}"
    );
    let span = error.span().expect("a contradiction carries a position");
    assert_eq!((span.line, span.column), (1, 13));

    let second =
        expect_error("to add(a : number, b : text)\n    give back b\nend\nsay add(1, 2)\n");
    let rendered = second.to_string();
    assert!(
        rendered.contains("Argument 2 of 'add'") && rendered.contains("text"),
        "the second argument must be reported as argument 2, got: {rendered}"
    );
    let span = second.span().expect("a contradiction carries a position");
    assert_eq!((span.line, span.column), (1, 22));
}

/// An unannotated parameter accepts anything, and an annotated parameter inside
/// the body is known to the analyzer — so `x + 1` returns a number where a
/// number is declared, and a reassignment inside the body is checked.
#[test]
fn edge_parameter_annotations_flow_into_the_body() {
    assert!(
        front_end_error("to id(x : number) : number\n    give back x + 1\nend\nsay id(1)\n")
            .is_none()
    );
    assert!(
        front_end_error("to show(x)\n    give back x\nend\nsay show(\"anything\")\n").is_none()
    );

    let reassigned =
        expect_error("to f(x : number)\n    set x to \"no\"\n    give back x\nend\nsay f(1)\n");
    let rendered = reassigned.to_string();
    assert!(
        rendered.contains("'x'") && rendered.contains("number") && rendered.contains("text"),
        "a parameter reassignment must be checked, got: {rendered}"
    );
}

/// A function whose declared return type is contradicted by a `give back` or
/// `return` is rejected at the return annotation; a matching or unknown return
/// is accepted.
#[test]
fn edge_return_contradiction_points_at_return_annotation() {
    for source in [
        "to f() : number\n    give back \"no\"\nend\nsay f()\n",
        "to f() : number\n    return \"no\"\nend\nsay f()\n",
    ] {
        let error = expect_error(source);
        let rendered = error.to_string();
        assert!(
            matches!(error, Error::Analyzer(_, _)),
            "a return contradiction is an analyzer error, got: {rendered}"
        );
        assert!(
            rendered.contains("'f'")
                && rendered.contains("give back")
                && rendered.contains("number")
                && rendered.contains("text"),
            "the return message must name the function and both types, got: {rendered}"
        );
        let span = error.span().expect("a contradiction carries a position");
        assert_eq!((span.line, span.column), (1, 8));
    }

    assert!(front_end_error("to f() : number\n    give back 1\nend\nsay f()\n").is_none());
    assert!(front_end_error(
        "to maybe(flag : yes/no) : text or nothing\n    if flag then\n        give back \"yes\"\n    else\n        give back nothing\n    end\nend\nsay maybe(yes)\n"
    )
    .is_none());
    assert!(front_end_error(
        "to untyped()\n    give back \"anything\"\nend\nto produce() : number\n    give back untyped()\nend\nsay produce()\n"
    )
    .is_none());
    assert_eq!(
        run("to maybe(flag : yes/no) : text or nothing\n    if flag then\n        give back \"yes\"\n    else\n        give back nothing\n    end\nend\nsay maybe(yes)\n"),
        vec!["yes"]
    );
}

/// A bare `give back` or `return` gives back `nothing`, so a function declared
/// to give back a concrete type contradicts its annotation just as a value
/// would; a `nothing` or optional return admits the bare form.
#[test]
fn edge_a_bare_give_back_is_checked_against_the_return_annotation() {
    for source in [
        "to f() : number\n    give back\nend\nsay f()\n",
        "to f() : number\n    return\nend\nsay f()\n",
    ] {
        let error = expect_error(source);
        let rendered = error.to_string();
        assert!(
            matches!(error, Error::Analyzer(_, _)),
            "a bare return contradiction is an analyzer error, got: {rendered}"
        );
        assert!(
            rendered.contains("'f'")
                && rendered.contains("give back")
                && rendered.contains("number")
                && rendered.contains("nothing"),
            "the message must name the function, the declared type and nothing, got: {rendered}"
        );
        assert_eq!(
            error.span().map(|span| (span.line, span.column)),
            Some((1, 8)),
            "the diagnostic must point at the return annotation, got: {rendered}"
        );
    }

    assert!(
        front_end_error("to f() : nothing\n    give back\nend\nsay f()\n").is_none(),
        "a function declared to give back nothing admits a bare return"
    );
    assert!(
        front_end_error("to f() : text or nothing\n    give back\nend\nsay f()\n").is_none(),
        "an optional return annotation admits a bare return"
    );
}

// ---------------------------------------------------------------------------
// Constants, fields and methods
// ---------------------------------------------------------------------------

/// A constant annotation checks its initial value and gives the constant a type.
#[test]
fn edge_constant_annotation_is_checked() {
    assert!(front_end_error("constant N : number to 1\nsay N\n").is_none());
    assert!(front_end_error("constant S : text or nothing to nothing\nsay S\n").is_none());

    let error = expect_error("constant N : number to \"no\"\n");
    let rendered = error.to_string();
    assert!(
        rendered.contains("'N'") && rendered.contains("number") && rendered.contains("text"),
        "a constant contradiction must name the constant and both types, got: {rendered}"
    );
    assert_eq!(
        error.span().map(|span| (span.line, span.column)),
        Some((1, 12))
    );
}

/// `has x : number` checks a default and a later `set Object.x`; an unannotated
/// field accepts anything.
#[test]
fn edge_field_annotation_checks_default_and_assignment() {
    assert!(front_end_error("object P\n    has x : number default 1\nend\nsay P.x\n").is_none());
    assert!(
        front_end_error("object P\n    has x : number\nend\nset P.x to 7\nsay P.x\n").is_none()
    );
    assert!(
        front_end_error("object P\n    has x\nend\nset P.x to \"anything\"\nsay P.x\n").is_none()
    );

    let default_error = expect_error("object P\n    has x : number default \"no\"\nend\n");
    let rendered = default_error.to_string();
    assert!(
        rendered.contains("'x'") && rendered.contains("number") && rendered.contains("text"),
        "a default contradiction must name the field and both types, got: {rendered}"
    );
    assert_eq!(
        default_error.span().map(|span| (span.line, span.column)),
        Some((2, 11))
    );

    let assignment_error = expect_error("object P\n    has x : number\nend\nset P.x to \"no\"\n");
    let rendered = assignment_error.to_string();
    assert!(
        rendered.contains("'x'") && rendered.contains("number") && rendered.contains("text"),
        "a property assignment contradiction must name both types, got: {rendered}"
    );
    let span = assignment_error
        .span()
        .expect("a contradiction carries a position");
    assert_eq!((span.line, span.column), (4, 1));
}

/// A method mutates its own fields through `this`, so `set this.x to …` is
/// checked against the field's annotation exactly as `set Object.x` is.
#[test]
fn edge_field_assignment_through_this_is_checked() {
    let good = "object Box\n    \
        has x : number default 1\n    \
        to can bump()\n        \
            set this.x to 2\n        \
            give back this.x\n        \
        end\n\
    end\n\
    say Box.bump()\n";
    assert!(
        front_end_error(good).is_none(),
        "a value matching the field annotation must be accepted through `this`"
    );

    let error = expect_error(
        "object Box\n    \
        has x : number default 1\n    \
        to can spoil()\n        \
            set this.x to \"text\"\n        \
        end\n\
    end\n\
    say Box.spoil()\n",
    );
    let rendered = error.to_string();
    assert!(
        matches!(error, Error::Analyzer(_, _)),
        "an in-method field contradiction is an analyzer error: {rendered}"
    );
    assert!(
        rendered.contains("'x'") && rendered.contains("number") && rendered.contains("text"),
        "the message must name the field and both types, got: {rendered}"
    );
    assert!(error.span().is_some());
}

/// Methods carry the same optional parameter and return annotations, checked at
/// the call site and at the return.
#[test]
fn edge_method_annotations_are_checked() {
    let source = "object Box\n    \
        has total default 0\n    \
        to can add(v : number) : number\n        \
            give back this.total + v\n        \
        end\n\
    end\n\
    set Box.total to 1\n\
    say Box.add(2)\n";
    assert!(front_end_error(source).is_none());

    let argument = expect_error(
        "object Box\n    \
        has total default 0\n    \
        to can add(v : number) : number\n        \
            give back this.total + v\n        \
        end\n\
    end\n\
    say Box.add(\"no\")\n",
    );
    let rendered = argument.to_string();
    assert!(
        rendered.contains("Argument 1 of 'add'") && rendered.contains("number"),
        "a method argument contradiction must name the method and types, got: {rendered}"
    );

    let returned = expect_error(
        "object Box\n    \
        has total default 0\n    \
        to can label() : text\n        \
            give back 1\n        \
        end\n\
    end\n\
    say Box.label()\n",
    );
    let rendered = returned.to_string();
    assert!(
        rendered.contains("'label'")
            && rendered.contains("give back")
            && rendered.contains("text")
            && rendered.contains("number"),
        "a method return contradiction must name the method and both types, got: {rendered}"
    );
}

// ---------------------------------------------------------------------------
// Syntax edges
// ---------------------------------------------------------------------------

/// A function literal has no declaration statement to key an annotation to, so
/// its parameter list still refuses the colon; a named function accepts it.
#[test]
fn edge_function_literal_parameters_still_refuse_annotations() {
    assert!(front_end_error("to f(x)\n    give back x\nend\nsay f(1)\n").is_none());
    assert!(
        front_end_error("set f to to (x) give back x * 2\nsay f(3)\n").is_none(),
        "an unannotated function literal must keep working"
    );

    let error = expect_error("set f to to (x : number) give back x * 2\nsay f(3)\n");
    assert!(
        error.span().is_some(),
        "an annotation on a function literal parameter must be refused with a position, got: {error}"
    );
    assert!(
        !error.to_string().is_empty(),
        "the refusal must carry a message"
    );
}

/// Every malformed annotation shape is a clean parser error with a position,
/// and no malformed shape is silently accepted.
#[test]
fn edge_malformed_annotations_return_errors() {
    for source in [
        "set x : to 1\n",
        "set x : list to 1\n",
        "set x : yes to 1\n",
        "set x : banana to 1\n",
        "set x : number : text to 1\n",
        "set x : number or to 1\n",
        "set x : list of to 1\n",
        "constant C : to 1\n",
        "to f(x :)\n    give back x\nend\n",
        "to f(x : number : text)\n    give back x\nend\n",
        "to f() :\n    give back 1\nend\n",
        "object P\n    has x :\nend\n",
    ] {
        let error = expect_error(source);
        assert!(
            error.span().is_some(),
            "malformed annotation `{}` must carry a position, got: {}",
            source.trim(),
            error
        );
        assert!(
            !error.to_string().is_empty(),
            "malformed annotation `{}` must carry a message",
            source.trim()
        );
    }
}

/// A pathological nesting of `list of` is a spanned parser error, not a stack
/// overflow.
#[test]
fn edge_deeply_nested_list_annotation_is_reported_not_overflowed() {
    let ty = "list of ".repeat(5000) + "number";
    let source = format!("set x : {ty} to 1\n");
    let error = expect_error(&source);
    let rendered = error.to_string();

    assert!(
        rendered.contains("Type annotation nests"),
        "a deeply nested list type must be refused by the nesting guard, got: {rendered}"
    );
    assert!(error.span().is_some());
}

/// The type words are not reserved and keep their old meaning before a colon;
/// a union or list annotation is read only after the colon has introduced it.
#[test]
fn edge_type_words_outside_an_annotation_stay_ordinary_names() {
    assert!(front_end_error(
        "set number to 1\nset text to \"a\"\nset list to [1]\nset anything to yes\nsay number\nsay text\nsay list\nsay anything\n"
    )
    .is_none());
}

// ---------------------------------------------------------------------------
// Method signatures are per declaring object, not global by method name
// ---------------------------------------------------------------------------

/// Two objects may declare the same method name with different annotations;
/// each call is checked against the object it names, and an unrelated receiver
/// such as a stdlib module is left alone.
#[test]
fn edge_two_objects_may_share_a_method_name_with_different_annotations() {
    let good = "object A\n    \
        to can add(x : number)\n        \
            give back x\n    \
        end\n\
    end\n\
    object B\n    \
        to can add(x : text)\n        \
            give back x\n    \
        end\n\
    end\n\
    say A.add(1)\n\
    say B.add(\"t\")\n";
    assert!(
        front_end_error(good).is_none(),
        "each object's call must be checked against its own declaration"
    );

    let wrong_a = "object A\n    \
        to can add(x : number)\n        \
            give back x\n    \
        end\n\
    end\n\
    object B\n    \
        to can add(x : text)\n        \
            give back x\n    \
        end\n\
    end\n\
    say A.add(\"no\")\n";
    let error = expect_error(wrong_a);
    let rendered = error.to_string();
    assert!(
        rendered.contains("Argument 1 of 'add'")
            && rendered.contains("number")
            && rendered.contains("text"),
        "the call on A must be checked against A's number annotation, got: {rendered}"
    );
    assert_eq!(
        error.span().map(|span| span.line),
        Some(2),
        "the diagnostic must point at A's parameter, not B's, got: {rendered}"
    );

    let wrong_b = "object A\n    \
        to can add(x : number)\n        \
            give back x\n    \
        end\n\
    end\n\
    object B\n    \
        to can add(x : text)\n        \
            give back x\n    \
        end\n\
    end\n\
    say B.add(1)\n";
    let error = expect_error(wrong_b);
    let rendered = error.to_string();
    assert!(
        rendered.contains("Argument 1 of 'add'")
            && rendered.contains("number")
            && rendered.contains("text"),
        "the call on B must be checked against B's text annotation, got: {rendered}"
    );
    assert_eq!(
        error.span().map(|span| span.line),
        Some(7),
        "the diagnostic must point at B's parameter, not A's, got: {rendered}"
    );
}

/// A user method named like a member of an unrelated receiver must not be
/// applied to that receiver.
#[test]
fn edge_unrelated_receivers_are_not_checked_against_a_user_method_signature() {
    let source = "object Box\n    \
        to can parse(x : number)\n        \
            give back x\n    \
        end\n\
    end\n\
    say Box.parse(1)\n\
    say json.parse(\"{}\")\n";
    assert!(
        front_end_error(source).is_none(),
        "json.parse takes text; Box's number annotation must not reject it"
    );

    let wrong = "object Box\n    \
        to can parse(x : number)\n        \
            give back x\n    \
        end\n\
    end\n\
    say Box.parse(\"no\")\n";
    let error = expect_error(wrong);
    assert!(
        error.to_string().contains("Argument 1 of 'parse'"),
        "the actual object call is still checked, got: {error}"
    );
}

/// Only a receiver that names the object declaration itself (`Counter.bump(..)`)
/// or `this` is checked against a method's parameter annotation. A variable
/// holding an object is the gradual unknown, as SPEC.md "Type Annotations" and
/// docs/GRAMMAR.md §4.6 document: the analyzer does not track what a variable
/// holds, so an instance call is not checked against the declaration.
#[test]
fn edge_a_variable_receiver_is_the_gradual_unknown_for_method_parameters() {
    let instance_call = "object Counter\n    \
        has total default 0\n    \
        to can create()\n        \
            give back this\n    \
        end\n    \
        to can bump(v : number)\n        \
            set this.total to this.total + v\n        \
            give back this.total\n    \
        end\n\
    end\n\
    set c to Counter.create()\n\
    say c.bump(\"text\")\n";
    assert!(
        front_end_error(instance_call).is_none(),
        "a variable receiver is the gradual unknown, not a contradiction"
    );

    // The declaration receiver is the form the annotation does check.
    let declaration_call = "object Counter\n    \
        has total default 0\n    \
        to can bump(v : number)\n        \
            set this.total to this.total + v\n        \
            give back this.total\n    \
        end\n\
    end\n\
    say Counter.bump(\"text\")\n";
    let error = expect_error(declaration_call);
    assert!(
        error.to_string().contains("Argument 1 of 'bump'")
            && error.to_string().contains("number")
            && error.to_string().contains("text"),
        "the object declaration receiver is still checked, got: {error}"
    );
}

/// A same-scope rebinding of an object's name replaces that spelling's
/// binding, so a receiver on it is the new value rather than the object and
/// the object's method annotations are not applied to it.
#[test]
fn edge_a_same_scope_rebinding_of_an_object_is_the_value() {
    let source = "object Box\n    \
        to can add(x : number)\n        \
            give back x\n        \
        end\n    end\n\
    set Box to { add: to (x) give back x end }\n\
    say Box.add(\"text\")\n";
    assert!(
        front_end_error(source).is_none(),
        "a same-scope rebinding of the object name is not the object receiver: {:?}",
        front_end_error(source)
    );
}

/// A parameter, loop binder or `catch` binder spelled like an object shadows
/// the declaration: the receiver is that binding's value, not the object, so a
/// method's parameter annotation must not be applied to it.
#[test]
fn edge_a_shadowing_binder_is_not_the_object_receiver() {
    let parameter = "object Box\n    \
        to can add(x : number)\n        \
            give back x\n    \
        end\n\
    end\n\
    to f(Box)\n        \
        give back Box.add(\"text\")\n    \
    end\n\
    say f(1)\n";
    assert!(
        front_end_error(parameter).is_none(),
        "a parameter named like the object is not the object declaration"
    );

    let loop_binder = "object Box\n    \
        to can add(x : number)\n        \
            give back x\n    \
        end\n\
    end\n\
    for each Box in [1]\n    \
        say Box.add(\"text\")\n\
    end\n";
    let loop_error = front_end_error(loop_binder);
    assert!(
        loop_error.is_none(),
        "a loop binder named like the object is not the object declaration, got: {:?}",
        loop_error
    );

    // The object declaration itself is still checked.
    let declaration = "object Box\n    \
        to can add(x : number)\n        \
            give back x\n    \
        end\n\
    end\n\
    say Box.add(\"text\")\n";
    let error = expect_error(declaration);
    assert!(
        error.to_string().contains("Argument 1 of 'add'"),
        "the declaration receiver is still checked, got: {error}"
    );
}

/// The multiple-assignment form carries no annotation of its own, but a name it
/// assigns may already have a type from an earlier annotated `set`: the write
/// is that variable being written, so a contradicting value is rejected and a
/// satisfying one leaves the declaration in force.
#[test]
fn edge_multiple_assignment_checks_a_recorded_type() {
    let error = expect_error("set x : number to 1\nset x, y to \"a\", 2\nsay x\n");
    let rendered = error.to_string();
    assert!(
        matches!(error, Error::Analyzer(_, _)),
        "a multiple assignment that contradicts a declaration is the analyzer's to report, got: {rendered}"
    );
    assert!(
        rendered.contains("'x'") && rendered.contains("number") && rendered.contains("text"),
        "the message must name the binding and both types, got: {rendered}"
    );
    assert!(
        error.span().is_some(),
        "the contradiction must carry a position"
    );

    let later = expect_error("set x : number to 1\nset x, y to 3, 2\nset x to \"b\"\nsay x\n");
    assert!(
        later.to_string().contains("'x'") && later.to_string().contains("number"),
        "a satisfying multiple assignment must leave the declaration in force, got: {later}"
    );

    assert!(
        front_end_error("set a, b to \"a\", 2\nset a to 3\nsay a\nsay b\n").is_none(),
        "an unannotated name must stay at the gradual unknown"
    );
    assert_eq!(run("set a, b to \"a\", 2\nsay a\nsay b\n"), vec!["a", "2"]);

    let error = expect_error("set x, y to \"a\", 2\nset x : number to \"b\"\n");
    assert!(
        error.to_string().contains("'x'")
            && error.to_string().contains("number")
            && error.to_string().contains("text"),
        "a later annotated write is still checked, got: {error}"
    );
}

/// The multiple-assignment and property-assignment forms do not carry
/// annotations, so writing one is refused rather than silently dropped.
#[test]
fn edge_annotation_on_multiple_and_property_assignments_is_refused() {
    for (source, expected) in [
        (
            "set x : number, y to \"text\", 2\nsay x\nsay y\n",
            "multiple assignment",
        ),
        (
            "set P : number.x to \"text\"\nsay P.x\n",
            "property assignment",
        ),
    ] {
        let error = expect_error(source);
        let rendered = error.to_string();
        assert!(
            matches!(error, Error::Parser(_, _)),
            "an annotation on this form is a parser refusal, got: {rendered}"
        );
        assert!(
            rendered.contains(expected) && rendered.contains("annotation"),
            "the refusal must name the unsupported form and annotation, got: {rendered}"
        );
        assert!(error.span().is_some(), "the refusal must carry a position");
    }

    assert!(
        front_end_error("set x, y to 1, 2\nsay x\nsay y\n").is_none(),
        "unannotated multiple assignment must keep working"
    );
    assert!(
        front_end_error("object P\n    has x default 0\nend\nset P.x to 1\nsay P.x\n").is_none(),
        "unannotated property assignment must keep working"
    );
}

// ---------------------------------------------------------------------------
// Field annotations are resolved through `extends`
// ---------------------------------------------------------------------------

/// A child inherits its parent's annotated field; a write through the child is
/// checked against the parent's declaration, and a child field shadows it.
#[test]
fn edge_field_annotation_is_checked_through_extends() {
    let good = "object Base\n    \
        has x : number default 1\n\
    end\n\
    object Child extends Base\n\
    end\n\
    set Child.x to 2\n\
    say Child.x\n";
    assert!(
        front_end_error(good).is_none(),
        "a matching inherited field assignment must be accepted"
    );

    let wrong = "object Base\n    \
        has x : number default 1\n\
    end\n\
    object Child extends Base\n\
    end\n\
    set Child.x to \"no\"\n";
    let error = expect_error(wrong);
    let rendered = error.to_string();
    assert!(
        matches!(error, Error::Analyzer(_, _)),
        "an inherited field contradiction is the analyzer's to report: {rendered}"
    );
    assert!(
        rendered.contains("'x'") && rendered.contains("number") && rendered.contains("text"),
        "the message must name the field and both types, got: {rendered}"
    );
    assert_eq!(
        error.span().map(|span| span.line),
        Some(6),
        "the contradiction points at the assignment, got: {rendered}"
    );

    let through_this = "object Base\n    \
        has x : number default 1\n\
    end\n\
    object Child extends Base\n    \
        to can spoil()\n        \
            set this.x to \"no\"\n        \
        end\n\
    end\n\
    say Child.spoil()\n";
    let error = expect_error(through_this);
    assert!(
        error.to_string().contains("'x'")
            && error.to_string().contains("number")
            && error.to_string().contains("text"),
        "an in-method write to an inherited field must be checked, got: {error}"
    );

    let shadowed = "object Base\n    \
        has x : number default 1\n\
    end\n\
    object Child extends Base\n    \
        has x default \"text\"\n\
    end\n\
    set Child.x to \"text\"\n\
    say Child.x\n";
    assert!(
        front_end_error(shadowed).is_none(),
        "the child's own unannotated field shadows the parent's annotation"
    );
}

/// An inherited method carries the parent's annotations at a call on the child.
#[test]
fn edge_inherited_method_annotations_are_checked() {
    let source = "object Base\n    \
        to can add(v : number)\n        \
            give back v\n    \
        end\n\
    end\n\
    object Child extends Base\n\
    end\n\
    say Child.add(\"no\")\n";
    let error = expect_error(source);
    let rendered = error.to_string();
    assert!(
        rendered.contains("Argument 1 of 'add'")
            && rendered.contains("number")
            && rendered.contains("text"),
        "the inherited method's parameter annotation must be checked, got: {rendered}"
    );
}

/// A function declared inside another function body or a module binds its own
/// name in that scope only: it must not overwrite the signature of an outer
/// function of the same spelling for calls outside that body.
#[test]
fn edge_a_nested_function_does_not_overwrite_an_outer_signature() {
    let nested = "to f(x : number)\n    give back x\nend\n\
                  to g()\n    to f(x : text)\n        give back x\n    end\n    give back 0\nend\n\
                  say f(1)\n";
    assert!(
        front_end_error(nested).is_none(),
        "a function declared inside 'g' must not replace the outer 'f' signature"
    );
    assert_eq!(
        run(nested),
        vec!["1"],
        "the top-level call must still run the outer 'f'"
    );

    let wrong_outer = "to f(x : number)\n    give back x\nend\n\
                  to g()\n    to f(x : text)\n        give back x\n    end\n    give back 0\nend\n\
                  say f(\"no\")\n";
    let error = expect_error(wrong_outer);
    let rendered = error.to_string();
    assert!(
        matches!(error, Error::Analyzer(_, _))
            && rendered.contains("Argument 1 of 'f'")
            && rendered.contains("number")
            && rendered.contains("text"),
        "the top-level call is still checked against the outer 'f', got: {rendered}"
    );
    let span = error.span().expect("a contradiction carries a position");
    assert_eq!(
        (span.line, span.column),
        (1, 8),
        "the diagnostic must point at the outer parameter's colon, got: {rendered}"
    );

    let shadow_inside = "to f(x : number)\n    give back x\nend\n\
                  to g()\n    to f(x : text)\n        give back x\n    end\n    say f(1)\nend\n\
                  say f(1)\n";
    let error = expect_error(shadow_inside);
    let rendered = error.to_string();
    assert!(
        rendered.contains("Argument 1 of 'f'")
            && rendered.contains("text")
            && rendered.contains("number"),
        "inside 'g' the nested 'f' shadows the outer annotation, got: {rendered}"
    );
    assert_eq!(
        error.span().map(|span| span.line),
        Some(5),
        "the diagnostic must point at the nested parameter's colon, got: {rendered}"
    );

    let module_shadow = "to f(x : number)\n    give back x\nend\n\
                         module M\n    to f(x : text)\n        give back x\n    end\n    export all\nend\n\
                         say f(1)\n";
    assert!(
        front_end_error(module_shadow).is_none(),
        "a function declared inside a module must not replace the outer 'f' signature"
    );
}

/// A nested callable's `give back`/`return` is its own, not the enclosing
/// annotated function's: an unannotated function, method or function literal
/// written inside a function declared `: number` may return any value without
/// being checked against that outer declaration.
#[test]
fn edge_a_nested_unannotated_function_is_not_checked_against_the_outer_return() {
    for source in [
        // A nested named function returning text inside a `: number` function.
        "to outer() : number\n    to inner()\n        give back \"hello\"\n    end\n    give back 1\nend\nsay outer()\n",
        // The same with the `return` spelling.
        "to outer() : number\n    to inner()\n        return \"hello\"\n    end\n    return 1\nend\nsay outer()\n",
        // A function literal whose body returns text inside a `: number` function.
        "to outer() : number\n    set f to to (x) give back \"text\"\n    give back 1\nend\nsay outer()\n",
        // A nested unannotated function inside a `: text` method body.
        "object Box\n    has n : number\n    to outer() : text\n        to inner()\n            give back 1\n        end\n        give back \"ok\"\n    end\nend\nsay Box.outer()\n",
        // A function literal inside an annotated method.
        "object Box\n    has n : number\n    to outer() : number\n        set f to to (x) give back \"no\"\n        give back 2\n    end\nend\nsay Box.outer()\n",
        // The nested unannotated function is checked against nothing at all:
        // a value of the outer type would be fine, any other value is too.
        "to outer() : number\n    to inner()\n        give back nothing\n    end\n    to other()\n        give back yes\n    end\n    give back 1\nend\nsay outer()\n",
    ] {
        assert!(
            front_end_error(source).is_none(),
            "a nested unannotated callable must not be checked against the outer return type:\n{}",
            source
        );
    }

    // A nested *annotated* function is still checked against its own
    // declaration, and the outer declaration still applies to the outer body
    // after the nested one has been walked.
    let nested_contradiction = "to outer() : number\n    to inner() : text\n        give back 1\n    end\n    give back 1\nend\nsay outer()\n";
    let error = expect_error(nested_contradiction);
    let rendered = error.to_string();
    assert!(
        rendered.contains("'inner'") && rendered.contains("text") && rendered.contains("number"),
        "a nested annotated function is checked against its own return type, got: {rendered}"
    );
    assert_eq!(
        error.span().map(|span| span.line),
        Some(2),
        "the diagnostic must point at the nested function's return annotation, got: {rendered}"
    );

    let outer_contradiction = "to outer() : number\n    to inner()\n        give back \"hello\"\n    end\n    give back \"no\"\nend\nsay outer()\n";
    let error = expect_error(outer_contradiction);
    let rendered = error.to_string();
    assert!(
        rendered.contains("'outer'") && rendered.contains("number") && rendered.contains("text"),
        "the outer body's own return must still be checked after a nested function, got: {rendered}"
    );
    assert_eq!(
        error.span().map(|span| span.line),
        Some(1),
        "the diagnostic must point at the outer return annotation, got: {rendered}"
    );
}

/// An annotated `set` records its type where the VM actually writes the name.
///
/// A `set` writes to the innermost live scope that already holds the name and
/// to the program's own scope otherwise, so an annotated `set` inside a function
/// or a branch binds a program-level name unless an inner binding already holds
/// it. A later unannotated `set` of that same name is therefore checked, and a
/// name annotated in one function does not leak into an unrelated function's
/// parameter or local of another spelling.
#[test]
fn edge_an_annotated_set_lands_where_the_vm_writes_it() {
    // The write lands on the program scope, so the type follows the name.
    let same_global =
        "to f()\n    set x : number to 1\nend\nto g()\n    set x to \"text\"\nend\nsay x\n";
    let error = expect_error(same_global);
    let rendered = error.to_string();
    assert!(
        rendered.contains("'x'") && rendered.contains("number") && rendered.contains("text"),
        "an annotated set in a function body binds the global the VM writes, got: {rendered}"
    );
    assert_eq!(
        error.span().map(|span| (span.line, span.column)),
        Some((5, 5)),
        "the diagnostic must point at the unannotated `set` that contradicts the declaration, got: {rendered}"
    );

    // An annotated `set` inside an `if` body also writes the program scope.
    let inside_branch = "if yes then\n    set x : number to 1\nend\nset x to \"text\"\n";
    let error = expect_error(inside_branch);
    let rendered = error.to_string();
    assert!(
        rendered.contains("'x'") && rendered.contains("number") && rendered.contains("text"),
        "an annotated set inside a branch binds the global the VM writes, got: {rendered}"
    );

    // A name already held by an inner scope keeps the write there: a parameter
    // annotated in one function does not leak to a different function.
    let separate_params = "to f(a : number)\n    set a to 2\n    give back a\nend\n\
                           to g(a)\n    set a to \"text\"\n    give back a\nend\n\
                           say f(1)\nsay g(2)\n";
    assert!(
        front_end_error(separate_params).is_none(),
        "an annotated parameter in one function must not leak into another function"
    );
    assert_eq!(
        run(separate_params),
        vec!["2", "text"],
        "the annotated parameter must run as written"
    );

    // Two functions that each `set` the same spelling with no local binding
    // write the same program-level variable, so the second write is checked.
    let shared_program_name = "to f()\n    set y : number to 1\n    give back y\nend\n\
                     to g()\n    set y to \"text\"\n    give back y\nend\n\
                     say f()\nsay g()\n";
    let error = expect_error(shared_program_name);
    assert!(
        error.to_string().contains("'y'")
            && error.to_string().contains("number")
            && error.to_string().contains("text"),
        "a `set` with no local binding writes the same program-level name in both bodies, got: {error}"
    );

    // Types do not survive from one `analyze` call to the next on one analyzer:
    // a program with no annotations of its own is not checked against a
    // previous program's types.
    let first = parse_source("set x : number to 1\nsay x\n");
    let second = parse_source("set x to \"text\"\nsay x\n");
    let mut analyzer = redblue::analyzer::Analyzer::new();
    analyzer
        .analyze(&first)
        .expect("the annotated program should analyze");
    analyzer
        .analyze(&second)
        .expect("a fresh program must not inherit the previous program's types");
}

/// Parses `source` into a `Program` for a test that reuses one analyzer.
fn parse_source(source: &str) -> redblue::parser::Program {
    let tokens = Lexer::tokenize(source).expect("the source should lex");
    parse(tokens).expect("the source should parse")
}

/// Arithmetic over operands the analyzer cannot prove are numbers is the
/// gradual unknown, not a number: only a number on both sides makes the result
/// a number, so a contradictory annotation is still reported when both sides
/// are known and silence holds when either side is unknown.
#[test]
fn edge_arithmetic_over_unknown_operands_is_the_gradual_unknown() {
    // Both sides known to be numbers: the result is a number, so a text
    // declaration is still rejected.
    let error = expect_error("set x : text to 1 - 2\nsay x\n");
    assert!(
        error.to_string().contains("number") && error.to_string().contains("text"),
        "a known-number subtraction must still be a number, got: {error}"
    );
    let error = expect_error("set x : text to -1\nsay x\n");
    assert!(
        error.to_string().contains("number") && error.to_string().contains("text"),
        "negating a number must still be a number, got: {error}"
    );

    // An operand the analyzer cannot prove is a number leaves the result
    // unknown, so neither declaration is contradicted.
    for source in [
        "set x : number to nothing - 1\nsay x\n",
        "set x : text to nothing - 1\nsay x\n",
        "set x : number to [1] * 2\nsay x\n",
        "set x : text to [1] * 2\nsay x\n",
        "set x : number to {a: 1} / 2\nsay x\n",
        "set x : text to {a: 1} / 2\nsay x\n",
        "set x : number to -\"text\"\n",
        "set x : text to -\"text\"\n",
        "set y to 1\nset x : number to y - 1\nsay x\n",
        "set y to 1\nset x : text to y - 1\nsay x\n",
    ] {
        assert!(
            front_end_error(source).is_none(),
            "arithmetic on an unknown operand must stay silent:\n{}",
            source
        );
    }

    // With both names annotated number the result is a number again.
    let error = expect_error(
        "to f(a : number, b : number) : text\n    give back a - b\nend\nsay f(1, 2)\n",
    );
    assert!(
        error.to_string().contains("number") && error.to_string().contains("text"),
        "subtracting two annotated numbers must be a number, got: {error}"
    );
}

/// An annotation contradiction is reported even in code the program never
/// executes: a branch that is not taken, a loop body and a function that is
/// never called are all still checked before anything runs.
#[test]
fn edge_annotations_in_never_executed_code_are_still_reported() {
    for (source, expected_line) in [
        (
            "if no then\n    set x : number to \"text\"\nend\nsay \"done\"\n",
            2usize,
        ),
        (
            "repeat 1 times\n    set x : number to \"text\"\nend\nsay \"done\"\n",
            2,
        ),
        (
            "to unused()\n    set x : number to \"text\"\nend\nsay \"done\"\n",
            2,
        ),
    ] {
        let tokens = Lexer::tokenize(source).expect("the source should lex");
        let ast = parse(tokens).expect("the source should parse");
        let analyzed = redblue::analyzer::analyze(&ast);
        assert!(
            analyzed.is_err(),
            "an annotation contradiction inside never-executed code must still be reported:\n{source}"
        );
        let error = analyzed.expect_err("the failure was just asserted");
        assert!(
            matches!(error, Error::Analyzer(_, _)),
            "the contradiction is the analyzer's to report, got: {error}"
        );
        let rendered = error.to_string();
        assert!(
            rendered.contains("'x'") && rendered.contains("number") && rendered.contains("text"),
            "the message must name the binding, the declared type and the value's type, got: {rendered}"
        );
        assert_eq!(
            error.span().map(|span| span.line),
            Some(expected_line),
            "the contradiction must point at the declaring colon, got: {rendered}"
        );
    }

    // The same shapes without annotations still run, and an untaken branch is
    // still not executed at runtime.
    assert_eq!(
        run("if no then\n    set x : number to 1\nend\nsay \"done\"\n"),
        vec!["done"]
    );
}

/// A union parameter accepts every member at the call site and rejects a type
/// that is none of them, naming the parameter, its union and the argument's
/// type at the parameter annotation.
#[test]
fn edge_a_union_argument_accepts_each_member_and_rejects_a_third_type() {
    let source = "to show(v : number or text) : text\n    give back \"ok\"\nend\n";
    assert!(
        front_end_error(&format!("{source}say show(1)\n")).is_none(),
        "a number argument must satisfy `number or text`"
    );
    assert!(
        front_end_error(&format!("{source}say show(\"x\")\n")).is_none(),
        "a text argument must satisfy `number or text`"
    );
    let rejected = format!("{source}say show(yes)\n");
    let tokens = Lexer::tokenize(&rejected).expect("the rejected program should lex");
    let ast = parse(tokens).expect("the rejected program should parse");
    assert!(
        redblue::analyzer::analyze(&ast).is_err(),
        "a union parameter must reject a type outside its members"
    );
    let error = expect_error(&rejected);
    let rendered = error.to_string();
    assert!(
        rendered.contains("Argument 1 of 'show'")
            && rendered.contains("number or text")
            && rendered.contains("yes/no"),
        "the union argument rejection must name the argument and both types, got: {rendered}"
    );
    assert_eq!(
        error.span().map(|span| (span.line, span.column)),
        Some((1, 11)),
        "the rejection must point at the parameter annotation, got: {rendered}"
    );
}

/// A generic list return annotation checks the list's element types as well as
/// being a list, and a non-list return contradicts it.
#[test]
fn edge_a_generic_list_return_annotation_checks_the_returned_list() {
    assert!(
        front_end_error("to nums() : list of number\n    give back [1, 2]\nend\nsay nums()\n")
            .is_none(),
        "a list of numbers must satisfy `list of number`"
    );

    let element =
        expect_error("to nums() : list of number\n    give back [\"a\"]\nend\nsay nums()\n");
    let rendered = element.to_string();
    assert!(
        matches!(element, Error::Analyzer(_, _)),
        "a mismatched list return must be an analyzer error, got: {rendered}"
    );
    assert!(
        rendered.contains("'nums'")
            && rendered.contains("list of number")
            && rendered.contains("list of text"),
        "the return rejection must name the function and both list types, got: {rendered}"
    );
    assert!(element.span().is_some());

    let not_list = expect_error("to nums() : list of number\n    give back 5\nend\nsay nums()\n");
    let rendered = not_list.to_string();
    assert!(
        rendered.contains("'nums'")
            && rendered.contains("list of number")
            && rendered.contains("number"),
        "a non-list return must be refused against the declared list type, got: {rendered}"
    );
    assert!(not_list.span().is_some());
}

/// An optional generic list annotation admits `nothing` and a list of its
/// member type, and rejects a list whose element type is a different concrete
/// type.
#[test]
fn edge_an_optional_list_argument_admits_nothing_and_rejects_a_mismatched_list() {
    let source = "to take(xs : list of text or nothing) : text\n    give back \"ok\"\nend\n";
    assert!(
        front_end_error(&format!("{source}say take(nothing)\n")).is_none(),
        "an optional list annotation must admit nothing"
    );
    assert!(
        front_end_error(&format!("{source}say take([\"a\", \"b\"])\n")).is_none(),
        "an optional list annotation must admit a list of its member type"
    );
    assert!(
        front_end_error(&format!("{source}say take([])\n")).is_none(),
        "an empty list is compatible with the generic element type"
    );
    let rejected = format!("{source}say take([1])\n");
    let tokens = Lexer::tokenize(&rejected).expect("the rejected program should lex");
    let ast = parse(tokens).expect("the rejected program should parse");
    assert!(
        redblue::analyzer::analyze(&ast).is_err(),
        "an optional list annotation must reject a list of another type"
    );
    let error = expect_error(&rejected);
    let rendered = error.to_string();
    assert!(
        rendered.contains("Argument 1 of 'take'")
            && rendered.contains("list of text or nothing")
            && rendered.contains("list of number"),
        "the optional list rejection must name the argument and both types, got: {rendered}"
    );
    assert!(error.span().is_some());
}
