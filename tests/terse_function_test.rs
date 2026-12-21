//! Terse `fn` function declarations alongside the English `to` spelling.
//!
//! `fn name(...)` builds the same `Statement::Function` as `to name(...)`, so
//! both spellings must run identically and compile to byte-identical bytecode.

use redblue::formatter::{self, FormatStyle};
use redblue::lexer::Lexer;
use redblue::{analyzer, compile_source, parser, run_isolated, Error};

fn run_output(source: &str) -> Result<Vec<String>, Error> {
    let tokens = Lexer::tokenize(source)?;
    let ast = parser::parse(tokens)?;
    analyzer::analyze(&ast)?;
    let (mut vm, result) = run_isolated(&ast);
    result.map(|_| vm.take_output())
}

fn bytecode(source: &str) -> Vec<u8> {
    compile_source(source)
        .unwrap_or_else(|e| panic!("source should compile:\n{}\n{}", source, e))
        .encode()
}

fn assert_same_behavior(english: &str, terse: &str, label: &str) {
    assert_eq!(
        bytecode(terse),
        bytecode(english),
        "{}: terse and English sources must build identical bytecode",
        label
    );
    assert_eq!(
        run_output(terse).unwrap_or_else(|e| panic!("{}: terse failed: {e}", label)),
        run_output(english).unwrap_or_else(|e| panic!("{}: English failed: {e}", label)),
        "{}: terse output differs from English",
        label
    );
}

fn parse_error(source: &str) -> Error {
    let tokens = Lexer::tokenize(source).expect("source should lex");
    parser::parse(tokens).expect_err("source should be refused by the parser")
}

#[test]
fn terse_fn_matches_english_function_bytecode_and_output() {
    let english = "\
to add(a, b)
    set total to a + b
    give back total
end
say add(2, 3)
";
    let terse = "\
fn add(a, b)
    let total = a + b
    ret total
end
say add(2, 3)
";
    assert_eq!(
        run_output(terse).expect("terse fn program should run"),
        vec!["5".to_string()]
    );
    assert_same_behavior(english, terse, "fn declaration");
}

#[test]
fn edge_fn_nested_recursion_unicode_and_annotations_match_english() {
    let english = "\
to factorial(n)
    if n <= 1 then
        give back 1
    end
    give back n * factorial(n - 1)
end
to zero()
    give back 0
end
to typed(x : number) : number
    give back x + 1
end
to 名前(x)
    give back x * 2
end
say factorial(5)
say zero()
say typed(2)
say 名前(4)
";
    let terse = "\
fn factorial(n)
    if n <= 1 then
        ret 1
    end
    ret n * factorial(n - 1)
end
fn zero()
    ret 0
end
fn typed(x : number) : number
    ret x + 1
end
fn 名前(x)
    ret x * 2
end
say factorial(5)
say zero()
say typed(2)
say 名前(4)
";
    assert_same_behavior(english, terse, "recursive, zero-arg, typed and unicode fn");
    assert_eq!(
        run_output(terse).expect("terse fn variants should run"),
        vec![
            "120".to_string(),
            "0".to_string(),
            "3".to_string(),
            "8".to_string()
        ]
    );

    // A nested terse declaration inside a function body is the same AST too.
    let nested_english = "\
to outer()
    to inner(x)
        give back x + 1
    end
    give back inner(4)
end
say outer()
";
    let nested_terse = "\
fn outer()
    fn inner(x)
        ret x + 1
    end
    ret inner(4)
end
say outer()
";
    assert_same_behavior(
        nested_english,
        nested_terse,
        "nested terse function declaration",
    );
}

#[test]
fn edge_fn_formatter_projects_between_terse_and_canonical_english() {
    let english = "\
// classify a number
to classify(n)
    set twice to n * 2
    if twice is greater than 6 then
        give back \"big\"
    end
    give back \"small\"
end
say classify(2)
";
    let terse = formatter::format_with_style(english, FormatStyle::Terse)
        .expect("terse formatting should succeed");
    assert!(
        terse.contains("\nfn classify(n)\n"),
        "terse style must spell function declarations with `fn`, got:\n{}",
        terse
    );
    assert!(
        !terse
            .lines()
            .any(|line| line.trim_start().starts_with("to classify")),
        "terse style must not leave the English `to` keyword, got:\n{}",
        terse
    );
    assert_same_behavior(english, &terse, "terse fn formatting");

    assert_eq!(
        formatter::format_with_style(&terse, FormatStyle::Terse).expect("terse twice"),
        terse,
        "terse fn output must be idempotent"
    );

    // `canonical` is the English style, so compact aliases normalize back.
    let canonical = formatter::format_with_style(&terse, FormatStyle::English)
        .expect("canonical formatting should succeed");
    assert!(
        canonical.contains("\nto classify(n)\n"),
        "canonical style must normalize `fn` back to `to`, got:\n{}",
        canonical
    );
    assert!(
        !canonical
            .lines()
            .any(|line| line.trim_start().starts_with("fn ")),
        "canonical style must not leave `fn`, got:\n{}",
        canonical
    );
    assert_same_behavior(&terse, &canonical, "fn normalized to English");
}

#[test]
fn edge_fn_remains_an_ordinary_identifier() {
    // `fn` is contextual like `let`/`ret`, not reserved: a variable or
    // function may keep the name, and call/index/property/index-word shapes
    // must not be swallowed as declarations.
    let variable = "\
to probe()
    set fn to [10, 20]
    fn at 0
    fn[1]
    set first to fn at 0
    set second to fn[1]
    give back first + second
end
say probe()
";
    assert_eq!(
        run_output(variable).expect("`fn` index forms should run"),
        vec!["30".to_string()]
    );

    let arithmetic = "\
to probe()
    set fn to 4
    fn + 1
    fn is 4
    give back fn
end
say probe()
";
    assert_eq!(
        run_output(arithmetic).expect("`fn` arithmetic forms should run"),
        vec!["4".to_string()]
    );

    let function_named_fn = "\
to fn(x)
    give back x * 2
end
say fn(3)
fn(4)
";
    assert_eq!(
        run_output(function_named_fn).expect("a function named `fn` should run"),
        vec!["6".to_string()]
    );

    let property = "\
to probe()
    set fn to {x: 7}
    give back fn.x
end
say probe()
";
    assert_eq!(
        run_output(property).expect("property access on `fn` should run"),
        vec!["7".to_string()]
    );
}

#[test]
fn edge_fn_at_tight_parameter_list_is_a_declaration_but_spaced_at_is_an_index() {
    // The parameter list tight against `at` is the declaration named `at`;
    // a spaced `fn at (x)` or `fn at 0` is still an index on the variable `fn`.
    let english = "\
to at(x)
    give back x + 1
end
say at(4)
";
    let terse = "\
fn at(x)
    ret x + 1
end
say at(4)
";
    assert_same_behavior(english, terse, "function declaration named `at`");
    assert_eq!(
        run_output(terse).expect("`fn at(x)` declaration should run"),
        vec!["5".to_string()]
    );

    let spaced_index = "\
to probe()
    set fn to [10, 20]
    set x to 1
    give back fn at (x)
end
say probe()
";
    assert_eq!(
        run_output(spaced_index).expect("`fn at (x)` should parse as an index expression"),
        vec!["20".to_string()]
    );

    let worded_index = "\
to probe()
    set fn to [10, 20]
    give back fn at 0
end
say probe()
";
    assert_eq!(
        run_output(worded_index).expect("`fn at 0` should parse as an index expression"),
        vec!["10".to_string()]
    );
}

#[test]
fn edge_fn_malformed_headers_fail_cleanly_with_parser_errors() {
    let unclosed = "fn add(a,\nend\n";
    let unclosed_error = parse_error(unclosed);
    assert!(
        matches!(unclosed_error, Error::Parser(_, _)),
        "unclosed fn header must be a parser error, got {:?}",
        unclosed_error
    );
    assert!(
        unclosed_error.message().contains("Expected RightParen"),
        "unclosed fn header must name the missing ')', got: {}",
        unclosed_error.message()
    );
    assert!(compile_source(unclosed).is_err());
    assert!(formatter::format_with_style(unclosed, FormatStyle::Terse).is_err());

    let bad_param = "fn add(a, 1)\nend\n";
    let bad_param_error = parse_error(bad_param);
    assert!(
        matches!(bad_param_error, Error::Parser(_, _)),
        "bad fn parameter must be a parser error, got {:?}",
        bad_param_error
    );
    assert!(
        bad_param_error.message().contains("Expected RightParen"),
        "bad fn parameter must name the missing ')', got: {}",
        bad_param_error.message()
    );

    let missing_end = "fn add(a)\n    ret a\n";
    let missing_end_error = parse_error(missing_end);
    assert!(
        matches!(missing_end_error, Error::Parser(_, _)),
        "unterminated fn header must be a parser error, got {:?}",
        missing_end_error
    );
    assert!(
        missing_end_error.message().contains("Expected 'end'"),
        "unterminated fn must name the missing 'end', got: {}",
        missing_end_error.message()
    );

    // A literal where the name belongs used to split into separate expression
    // statements silently; it must now fail at the header.
    let literal_name = "fn 5()\nend\n";
    let literal_name_error = parse_error(literal_name);
    assert!(
        matches!(literal_name_error, Error::Parser(_, _)),
        "literal fn name must be a parser error, got {:?}",
        literal_name_error
    );
    assert!(
        literal_name_error
            .message()
            .contains("Expected function name"),
        "literal fn name must name the missing function name, got: {}",
        literal_name_error.message()
    );
}

#[test]
fn edge_fn_malformed_headers_match_verbose_to_diagnostics() {
    // The terse spelling shares the verbose callable parser, so the malformed
    // header diagnostics stay backwards-compatible word for word.
    let cases = [
        ("to add(a,\nend\n", "fn add(a,\nend\n"),
        ("to add(a, 1)\nend\n", "fn add(a, 1)\nend\n"),
        ("to add(a)\n    say a\n", "fn add(a)\n    say a\n"),
        ("to 5()\nend\n", "fn 5()\nend\n"),
    ];
    for (verbose, terse) in cases {
        let verbose_error = parse_error(verbose);
        let terse_error = parse_error(terse);
        assert_eq!(
            terse_error.message(),
            verbose_error.message(),
            "`{terse}` must give the same diagnostic as `{verbose}`"
        );
        assert!(
            matches!(verbose_error, Error::Parser(_, _)),
            "verbose malformed header must be a parser error, got {:?}",
            verbose_error
        );
    }
}

#[test]
fn edge_terse_keywords_mix_with_english_and_empty_bodies() {
    let english = "\
to noop()
end
to combine(a, b)
    set total to a + b
    if total is greater than 10 then
        give back total
    end
    give back 0
end
say combine(4, 9)
";
    let mixed = "\
fn noop()
end
to combine(a, b)
    let total = a + b
    if total is greater than 10 then
        ret total
    end
    ret 0
end
say combine(4, 9)
";
    assert_same_behavior(english, mixed, "mixed terse and English keywords");
    assert_eq!(
        run_output(mixed).expect("mixed terse and English program should run"),
        vec!["13".to_string()]
    );
}

#[test]
fn edge_terse_malformed_let_fn_ret_headers_report_parser_errors() {
    let cases = [
        "let x to 5\n",
        "let value =\n",
        "fn add(a,\n",
        "fn 5()\nend\n",
        "ret (1\n",
    ];
    for source in cases {
        let tokens = Lexer::tokenize(source).expect("malformed source should still lex");
        let result = parser::parse(tokens);
        assert!(
            result.is_err(),
            "malformed terse header {source:?} must be refused by the parser"
        );
        assert!(compile_source(source).is_err());
    }
}

#[test]
fn edge_terse_keywords_are_ordinary_identifiers_together() {
    let source = "\
to probe()
    set let to 2
    set ret to 3
    set fn to 4
    set fn to fn + 1
    give back let + ret + fn
end
say probe()
";
    assert_eq!(
        run_output(source).expect("variables named let, ret and fn should run"),
        vec!["10".to_string()]
    );
}
