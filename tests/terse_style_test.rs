//! Terse aliases (`let ... =`, `ret`) and dual-style formatting.
//!
//! The aliases parse to the same statements the plain-English forms build, so
//! a formatted file in either style must produce identical bytecode and the
//! same output. Mixed assignment delimiters are the ambiguous boundary the
//! parser refuses rather than guessing one style.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use redblue::formatter::{self, FormatStyle, Formatter};
use redblue::lexer::Lexer;
use redblue::{analyzer, compile_source, parser, run_isolated, run_source, Error};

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

fn run_bytecode_output(source: &str) -> Result<Vec<String>, Error> {
    let chunk = compile_source(source)?;
    let mut vm = redblue::bytecode::vm::BytecodeVm::new();
    vm.run(&chunk)?;
    Ok(vm.take_output())
}

fn assert_same_behavior(english: &str, terse: &str, label: &str) {
    let terse_output = run_output(terse).unwrap_or_else(|e| {
        panic!(
            "{}: terse program failed to run: {}\nsource:\n{}",
            label, e, terse
        )
    });
    let english_output = run_output(english).unwrap_or_else(|e| {
        panic!(
            "{}: English program failed to run: {}\nsource:\n{}",
            label, e, english
        )
    });
    assert_eq!(
        terse_output, english_output,
        "{}: terse program output differs from English",
        label
    );
    assert_eq!(
        bytecode(terse),
        bytecode(english),
        "{}: terse and English sources must build identical bytecode",
        label
    );
}

#[test]
fn terse_ret_and_let_produce_the_same_output_as_english() {
    let english = "\
to add(a, b)
    set total to a + b
    give back total
end
say add(2, 3)
";
    let terse = "\
to add(a, b)
    let total = a + b
    ret total
end
say add(2, 3)
";
    assert_eq!(
        run_output(terse).expect("terse program should run"),
        run_output(english).expect("english program should run")
    );
    assert_same_behavior(english, terse, "simple function");
}

#[test]
fn terse_operators_match_the_english_comparisons() {
    let english = "\
to score(a, b)
    set total to a + b
    set label to \"low\"
    if total is greater than 5 then
        set label to \"high\"
    end
    if total is not 5 then
        set label to label + \"!\"
    end
    give back label
end
say score(2, 3)
say score(4, 5)
";
    let terse = "\
to score(a, b)
    let total = a + b
    let label = \"low\"
    if total > 5 then
        let label = \"high\"
    end
    if total != 5 then
        let label = label + \"!\"
    end
    ret label
end
say score(2, 3)
say score(4, 5)
";
    assert_same_behavior(english, terse, "symbolic operators");
    let terse_output = run_output(terse).expect("terse operator program should run");
    assert_eq!(
        terse_output,
        vec!["low".to_string(), "high!".to_string()],
        "the `!=` branch must run for score 9 only"
    );
}

#[test]
fn edge_terse_multiple_assignment_and_property_match_english() {
    let english = "\
to pair_sum()
    set a, b to 2, 3
    give back a * 10 + b
end
to bump(rec, by)
    set rec.count to rec.count + by
    give back rec.count
end
set box to {count: 1}
say pair_sum()
say bump(box, 4)
";
    let terse = "\
to pair_sum()
    let a, b = 2, 3
    ret a * 10 + b
end
to bump(rec, by)
    let rec.count = rec.count + by
    ret rec.count
end
let box = {count: 1}
say pair_sum()
say bump(box, 4)
";
    assert_same_behavior(english, terse, "multiple assignment and property");
    assert_eq!(
        run_output(terse).expect("terse program should run"),
        vec!["23".to_string(), "5".to_string()]
    );

    let formatted = formatter::format_with_style(english, FormatStyle::Terse)
        .expect("terse formatting should succeed");
    assert!(
        formatted.contains("let box = {count: 1}"),
        "got:\n{}",
        formatted
    );
    assert!(
        formatted.contains("let rec.count = rec.count + by"),
        "got:\n{}",
        formatted
    );
    assert_same_behavior(
        english,
        &formatted,
        "formatted multiple assignment and property",
    );
    let back = formatter::format_with_style(&formatted, FormatStyle::English)
        .expect("English round trip should succeed");
    assert_eq!(
        formatter::format(english).expect("default formatting"),
        back,
        "property and multiple-assignment formatting must round trip"
    );
}

#[test]
fn edge_terse_bare_ret_and_unary_operands_round_trip() {
    let english = "\
to choose(flag)
    if flag then
        give back
    end
    give back not no
end
to negative()
    give back -1
end
say choose(no)
say negative()
";
    let terse = "\
to choose(flag)
    if flag then
        ret
    end
    ret !no
end
to negative()
    ret -1
end
say choose(no)
say negative()
";
    assert_same_behavior(english, terse, "bare return and unary operators");
    let output = run_output(terse).expect("terse unary program should run");
    assert_eq!(
        output,
        vec!["yes".to_string(), "-1".to_string()],
        "`ret !no` is yes and `ret -1` returns a negative number"
    );

    let compact = formatter::format_with_style(english, FormatStyle::Terse)
        .expect("terse formatting should succeed");
    assert!(compact.contains("ret !no"), "got:\n{}", compact);
    assert!(compact.contains("ret -1"), "got:\n{}", compact);
    assert_same_behavior(english, &compact, "terse formatting of unary returns");
    let english_again = formatter::format_with_style(&compact, FormatStyle::English)
        .expect("English formatting should succeed");
    assert_same_behavior(english, &english_again, "English round trip");
}

#[test]
fn edge_terse_bare_ret_keeps_the_next_line_a_separate_statement() {
    // The reviewer's shape: a bare `give back` directly followed by a `set` in
    // the same block. The terse formatter writes the return as `ret` and the
    // assignment as `let … = …`, and `let` is deliberately an ordinary
    // identifier — so a `ret` that read its operand across the line break took
    // the `let` and then failed on the leftover name.
    let english = "\
to stop()
    give back
    set note to \"kept\"
end
say \"after\"
";
    let terse = formatter::format_with_style(english, FormatStyle::Terse)
        .expect("terse formatting should succeed");
    assert!(
        terse.contains("    ret\n    let note = \"kept\"\n"),
        "the bare return and the assignment must stay separate lines, got:\n{}",
        terse
    );
    assert_same_behavior(english, &terse, "bare return before an assignment");
    assert_eq!(
        run_output(&terse).expect("terse output should run"),
        vec!["after".to_string()]
    );

    // The same shape written by hand, without the formatter in between.
    let direct = "\
to probe()
    ret
    let note = \"kept\"
end
say \"after\"
";
    assert_eq!(
        run_output(direct).expect("a bare ret followed by let must run"),
        vec!["after".to_string()],
        "`ret` on its own line is a bare return, not a return of `let`"
    );

    // The operand must begin on the `ret` line: an operator that only appears
    // on the next line is not a continuation, so it stays a separate statement
    // and fails as one instead of silently becoming the return operand.
    let cross_line_operand = "to probe()\n    ret\n    + 1\nend\n";
    let error = run_output(cross_line_operand)
        .expect_err("an operand on the line after `ret` must not be swallowed");
    assert!(
        matches!(error, Error::Parser(_, _)),
        "expected a parser error, got {:?}",
        error
    );
}

#[test]
fn edge_variables_named_let_and_ret_keep_working() {
    let source = "\
set let to 4
set ret to 6
say let + ret
say ret == 6
say let != 5
";
    let output = run_output(source).expect("variables named let and ret must run");
    assert_eq!(
        output,
        vec!["10".to_string(), "yes".to_string(), "yes".to_string()]
    );

    let terse = formatter::format_with_style(source, FormatStyle::Terse)
        .expect("terse formatting should succeed");
    assert!(terse.contains("let let = 4"), "got:\n{}", terse);
    assert!(terse.contains("let ret = 6"), "got:\n{}", terse);
    assert_same_behavior(source, &terse, "variables named let and ret");

    let english = formatter::format_with_style(&terse, FormatStyle::English)
        .expect("English formatting should succeed");
    assert_eq!(english, formatter::format(source).expect("default format"));
    assert_eq!(
        formatter::format_with_style(&english, FormatStyle::Terse).expect("back to terse"),
        terse,
        "terse -> English -> terse must be stable"
    );
}

#[test]
fn edge_ret_identifier_forms_are_not_swallowed_by_the_alias() {
    let function_named_ret = "\
to ret(x)
    give back x + 1
end
to let(x)
    give back x * 2
end
to probe()
    ret(3)
    let(4)
    give back 10
end
say probe()
";
    assert_eq!(
        run_output(function_named_ret).expect("function named ret should run"),
        vec!["10".to_string()],
        "a tight `ret(3)` / `let(4)` is a call, not a return or assignment"
    );

    let index_forms = "\
to probe()
    set ret to [5, 6]
    ret[0]
    ret at 0
    give back ret[1]
end
say probe()
";
    assert_eq!(
        run_output(index_forms).expect("index expression statements on ret should run"),
        vec!["6".to_string()],
        "bracket and `at` index shapes on the variable ret keep their old meaning"
    );

    let subtraction_form = "\
to probe()
    set ret to 10
    ret - 1
    give back ret - 2
end
say probe()
";
    assert_eq!(
        run_output(subtraction_form).expect("subtraction expression statement on ret should run"),
        vec!["8".to_string()],
        "a spaced `ret - 1` is subtraction from the variable ret, not a return"
    );

    let spaced_return = "\
to paren()
    ret (1 + 2)
end
say paren()
";
    assert_eq!(
        run_output(spaced_return).expect("parenthesised spaced return should run"),
        vec!["3".to_string()],
        "a spaced `ret (expr)` returns the parenthesised expression"
    );
}

#[test]
fn edge_terse_return_of_at_stays_a_return() {
    // `at` is the index operator and also an ordinary name, so the terse
    // lookahead reads `ret at <operand>` as an index on a variable called
    // `ret`. A returned `at[…]` or `at(…)` therefore keeps its parentheses,
    // which is what makes the terse output parse back to the same tree.
    let unguarded = "to first()\n    let at = [5, 6]\n    ret at[0]\nend\nsay first()\n";
    let error = run_output(unguarded).expect_err("`ret at[0]` must not be a return");
    assert!(
        error.message().contains("Unknown variable 'ret'"),
        "the unguarded spelling indexes `ret`, got: {}",
        error.message()
    );

    // `to` is excluded from the index-operand check just like the mirrored
    // `let at` guard: `ret at to 5` is a parser error, not an index on `ret`.
    let at_to = "to probe()\n    ret at to 5\nend\n";
    let at_to_error = parser::parse(Lexer::tokenize(at_to).expect("`ret at to 5` must lex"))
        .expect_err("`ret at to 5` must not parse as an index on `ret`");
    assert!(
        matches!(at_to_error, Error::Parser(_, _)),
        "`ret at to 5` must fail in the parser, got {:?}",
        at_to_error
    );

    let index_form = "\
to first()
    set at to [5, 6]
    give back at[0]
end
say first()
";
    let terse = formatter::format_with_style(index_form, FormatStyle::Terse)
        .expect("terse formatting should succeed");
    assert!(terse.contains("ret (at[0])"), "got:\n{}", terse);
    assert_same_behavior(index_form, &terse, "return of an `at` index");

    let call_form = "\
to at(x)
    give back x + 1
end
to call_at()
    give back at(4)
end
say call_at()
";
    let terse_call = formatter::format_with_style(call_form, FormatStyle::Terse)
        .expect("terse formatting should succeed");
    assert!(terse_call.contains("ret (at(4))"), "got:\n{}", terse_call);
    assert_same_behavior(call_form, &terse_call, "return of an `at` call");

    // A chain or a binary expression rooted at `at[…]` starts with the same
    // ambiguous operand, so it is guarded too.
    let chain_form = "\
to chain()
    set at to [[1, 2]]
    give back at[0][1] + 1
end
say chain()
";
    let terse_chain = formatter::format_with_style(chain_form, FormatStyle::Terse)
        .expect("terse formatting should succeed");
    assert!(
        terse_chain.contains("ret (at[0][1] + 1)"),
        "got:\n{}",
        terse_chain
    );
    assert_same_behavior(chain_form, &terse_chain, "return of an `at` chain");

    // Subtraction is guarded too: `at - 1` prints a sign straight after `at`,
    // and a sign is how a negative operand begins (`ret at -1`).
    let difference = "\
to difference()
    set at to 9
    give back at - 1
end
say difference()
";
    let terse_difference = formatter::format_with_style(difference, FormatStyle::Terse)
        .expect("terse formatting should succeed");
    assert!(
        terse_difference.contains("ret (at - 1)"),
        "got:\n{}",
        terse_difference
    );
    assert_same_behavior(difference, &terse_difference, "return of `at - 1`");

    // Shapes whose second token is not an operand keep the bare `ret` form.
    let plain = "\
to plain()
    set at to {x: 7}
    give back at
end
to property()
    set at to {x: 8}
    give back at.x
end
to arithmetic()
    set at to 9
    give back at + 1
end
say plain()
say property()
say arithmetic()
";
    let terse_plain = formatter::format_with_style(plain, FormatStyle::Terse)
        .expect("terse formatting should succeed");
    assert!(
        terse_plain.contains("\n    ret at\n"),
        "got:\n{}",
        terse_plain
    );
    assert!(terse_plain.contains("ret at.x"), "got:\n{}", terse_plain);
    assert!(terse_plain.contains("ret at + 1"), "got:\n{}", terse_plain);
    assert!(
        !terse_plain.contains("ret (at"),
        "safe shapes must not gain parentheses, got:\n{}",
        terse_plain
    );
    assert_same_behavior(
        plain,
        &terse_plain,
        "bare, property and arithmetic `at` returns",
    );

    // Both directions round-trip, and the guarded form is idempotent.
    let english_again = formatter::format_with_style(&terse, FormatStyle::English)
        .expect("English formatting should succeed");
    assert_same_behavior(index_form, &english_again, "terse -> English");
    assert_eq!(
        formatter::format_with_style(&terse, FormatStyle::Terse).expect("terse twice"),
        terse,
        "the guarded form must be stable under terse formatting"
    );
    assert_eq!(
        formatter::format_with_style(&english_again, FormatStyle::Terse).expect("English -> terse"),
        terse,
        "English -> terse must reproduce the guarded form"
    );
}

#[test]
fn edge_ret_tight_minus_stays_subtraction() {
    // `ret-1` has no space between the name and the sign, so it is the
    // subtraction expression it always was, not the unary negative return
    // `ret -1`.
    let source = "\
to probe()
    set ret to 10
    ret-1
    give back ret
end
say probe()
";
    assert_eq!(
        run_output(source).expect("tight `ret-1` should still be a subtraction"),
        vec!["10".to_string()],
        "`ret-1` subtracts from the variable ret and does not return -1"
    );

    let terse = formatter::format_with_style(source, FormatStyle::Terse)
        .expect("terse formatting should succeed");
    assert!(
        terse.contains("ret - 1"),
        "the subtraction must stay a spaced subtraction, got:\n{}",
        terse
    );
    assert!(
        !terse.contains("ret -1"),
        "formatting must not turn `ret-1` into a negative return, got:\n{}",
        terse
    );
    assert_same_behavior(source, &terse, "tight `ret-1` subtraction");
}

#[test]
fn edge_terse_formats_return_keyword_as_ret_with_the_at_guard() {
    let english = "\
to answer()
    return 1 + 2
end
to at_index()
    set at to [5, 6]
    return at[1]
end
say answer()
say at_index()
";
    let terse = formatter::format_with_style(english, FormatStyle::Terse)
        .expect("terse formatting should succeed");
    assert!(
        terse.contains("ret 1 + 2"),
        "`return` must project to terse `ret`, got:\n{}",
        terse
    );
    assert!(
        terse.contains("ret (at[1])"),
        "a `return at[...]` must keep the terse `at` guard, got:\n{}",
        terse
    );
    assert!(
        !terse
            .lines()
            .any(|line| line.trim_start().starts_with("return ")),
        "terse style must not leave the English `return`, got:\n{}",
        terse
    );
    assert!(!terse.contains("give back"), "got:\n{}", terse);
    assert_same_behavior(english, &terse, "terse formatting of `return`");
    assert_eq!(
        run_output(&terse).expect("terse `return` output should run"),
        vec!["3".to_string(), "6".to_string()]
    );
    assert_eq!(
        formatter::format_with_style(&terse, FormatStyle::Terse).expect("terse twice"),
        terse,
        "terse `ret` output must be idempotent"
    );
    let english_again = formatter::format_with_style(&terse, FormatStyle::English)
        .expect("terse -> English should succeed");
    assert!(
        english_again
            .lines()
            .any(|line| line.trim() == "give back 1 + 2"),
        "terse `ret` maps back to the English `give back`, got:\n{}",
        english_again
    );
    assert_same_behavior(
        english,
        &english_again,
        "terse return projected back to English",
    );
}

#[test]
fn edge_terse_ret_adjacency_survives_tabs_and_crlf() {
    let build = |indent: &str, newline: &str| {
        let lines = [
            "to negative()".to_string(),
            format!("{indent}ret -1"),
            "end".to_string(),
            "to subtract()".to_string(),
            format!("{indent}set ret to 10"),
            format!("{indent}ret - 1"),
            format!("{indent}give back ret"),
            "end".to_string(),
            "say negative()".to_string(),
            "say subtract()".to_string(),
        ];
        lines.join(newline) + newline
    };

    for (label, source) in [
        ("tab-indented LF", build("\t", "\n")),
        ("CRLF", build("    ", "\r\n")),
        ("tab-indented CRLF", build("\t", "\r\n")),
    ] {
        assert_eq!(
            run_output(&source).unwrap_or_else(|e| panic!("{label}: source must run: {e}")),
            vec!["-1".to_string(), "10".to_string()],
            "{label}: `ret -1` must return -1 while `ret - 1` subtracts from the variable ret"
        );

        let terse = formatter::format_with_style(&source, FormatStyle::Terse)
            .unwrap_or_else(|e| panic!("{label}: terse formatting must succeed: {e}"));
        assert!(
            terse.lines().any(|line| line.trim() == "ret -1"),
            "{label}: negative return must stay `ret -1`, got:\n{terse}"
        );
        assert!(
            terse.lines().any(|line| line.trim() == "ret - 1"),
            "{label}: subtraction must stay `ret - 1`, got:\n{terse}"
        );
        assert_eq!(
            run_output(&terse).unwrap_or_else(|e| panic!("{label}: terse output must run: {e}")),
            vec!["-1".to_string(), "10".to_string()],
            "{label}: terse output must preserve the two meanings"
        );
        assert_eq!(
            formatter::format_with_style(&terse, FormatStyle::Terse)
                .unwrap_or_else(|e| panic!("{label}: second terse formatting failed: {e}")),
            terse,
            "{label}: terse formatting must be idempotent"
        );
    }

    let malformed = "to broken()\r\n\tret -\r\nend\r\n";
    let error = parser::parse(
        Lexer::tokenize(malformed).expect("malformed CRLF/tab source must still lex"),
    )
    .expect_err("a dangling `ret -` must be a clean parser error");
    assert!(
        matches!(error, Error::Parser(_, _)),
        "a dangling `ret -` must fail in the parser, got {:?}",
        error
    );
}

#[test]
fn edge_let_at_forms_stay_ordinary_index_expressions() {
    // `at` is not a reserved word and is also the index operator, so it needs
    // the same guard on `let` that `ret at 0` already has: with an operand
    // after it the statement is an index expression on the variable `let`,
    // not an assignment to a variable named `at`.
    let index_forms = "\
to probe()
    set let to [5, 6]
    let at 0
    set at to 1
    let at at
    give back let[1]
end
say probe()
";
    assert_eq!(
        run_output(index_forms).expect("`let at ...` index statements should run"),
        vec!["6".to_string()],
        "`let at 0` and `let at at` index the variable `let`; they are not assignments"
    );

    let assigned = "\
to assign()
    let at = 5
    give back at
end
say assign()
";
    assert_eq!(
        run_output(assigned).expect("`let at = 5` should assign"),
        vec!["5".to_string()],
        "an `at` with no operand after it is still the target name"
    );

    let formatted = formatter::format_with_style(assigned, FormatStyle::Terse)
        .expect("terse formatting should succeed");
    assert!(formatted.contains("let at = 5"), "got:\n{}", formatted);
    assert_same_behavior(assigned, &formatted, "assignment to a variable named at");
}

#[test]
fn edge_let_at_guard_keeps_mixed_and_bare_forms_as_clean_errors() {
    // The `at` guard must not turn a real mistake into a silent split: a mixed
    // delimiter after `at` is still the diagnostic it was.
    let mixed = "let at to 5\n";
    let error = parser::parse(Lexer::tokenize(mixed).expect("mixed form must lex"))
        .expect_err("`let at to 5` must be a parse error, not a split statement");
    assert!(
        matches!(error, Error::Parser(_, _)),
        "`let at to 5` must fail in the parser, got {:?}",
        error
    );
    assert!(
        error.message().contains("cannot be mixed"),
        "got: {}",
        error.message()
    );
    assert!(run_source(mixed).is_err(), "the mixed form must not run");
    assert!(
        formatter::format_with_style(mixed, FormatStyle::Terse).is_err(),
        "the formatter must refuse the mixed form too"
    );

    // `let at` has neither an operand nor an `=`: a clean parser error, never a
    // panic and never a silent two-statement split.
    let bare = "let at\n";
    let error = parser::parse(Lexer::tokenize(bare).expect("bare form must lex"))
        .expect_err("bare `let at` must be a parse error");
    assert!(
        matches!(error, Error::Parser(_, _)),
        "bare `let at` must fail in the parser, got {:?}",
        error
    );
}

#[test]
fn edge_english_not_keeps_its_space_before_a_number() {
    // `not1` would lex as a single identifier, so English `not` needs the space
    // for every operand, numbers included; terse `!` binds tight.
    let english = "\
to negate()
    give back not 1
end
say negate()
";
    let formatted_english = formatter::format(english).expect("English formatting should succeed");
    assert_eq!(
        formatted_english, english,
        "English `not` must keep its space before a numeric operand"
    );
    assert!(
        formatted_english.contains("give back not 1"),
        "got:\n{}",
        formatted_english
    );

    let terse = formatter::format_with_style(english, FormatStyle::Terse)
        .expect("terse formatting should succeed");
    assert!(terse.contains("ret !1"), "got:\n{}", terse);
    assert_eq!(
        formatter::format_with_style(&terse, FormatStyle::English).expect("terse -> English"),
        english,
        "the `not` spacing must survive the round trip"
    );
    assert_eq!(
        run_output(english).expect("`not 1` should run"),
        vec!["no".to_string()],
        "`not 1` is no"
    );
    assert_same_behavior(english, &terse, "unary not on a numeric literal");
}

#[test]
fn dual_style_formatter_round_trips_ast_bytecode_and_is_idempotent() {
    let source = "\
// leading comment
to classify(n)
    let twice = n * 2
    if twice > 6 and not (n == 3) then
        // inside the branch
        ret \"big\"
    end
    if n != 0 then
        let a, b = n, n + 1
        ret a + b
    end
    ret 0
end
say classify(2)
say classify(4)
";
    let english = formatter::format(source).expect("default English formatting should succeed");
    let explicit_english = formatter::format_with_style(source, FormatStyle::English)
        .expect("explicit English formatting should succeed");
    assert_eq!(
        explicit_english, english,
        "default formatting must be the canonical English style"
    );

    let terse = formatter::format_with_style(source, FormatStyle::Terse)
        .expect("terse formatting should succeed");
    let style_alias = formatter::format_style(source, FormatStyle::Terse)
        .expect("format_style should agree with format_with_style");
    assert_eq!(style_alias, terse);
    let _: formatter::Style = FormatStyle::Terse;

    assert!(terse.contains("let twice = n * 2"), "got:\n{}", terse);
    assert!(terse.contains("ret \"big\""), "got:\n{}", terse);
    assert!(terse.contains(" != "), "got:\n{}", terse);
    assert!(!terse.contains("give back"), "got:\n{}", terse);
    assert!(
        !terse
            .lines()
            .any(|line| line.trim_start().starts_with("set ")),
        "terse style must use `let`, got:\n{}",
        terse
    );
    assert!(terse.contains("// leading comment"), "got:\n{}", terse);
    assert!(terse.contains("// inside the branch"), "got:\n{}", terse);

    // Both styles are idempotent.
    assert_eq!(
        formatter::format_with_style(&english, FormatStyle::English).expect("English twice"),
        english
    );
    assert_eq!(
        formatter::format_with_style(&terse, FormatStyle::Terse).expect("terse twice"),
        terse
    );

    // Round trip both ways.
    assert_eq!(
        formatter::format_with_style(&terse, FormatStyle::English).expect("terse -> English"),
        english
    );
    assert_eq!(
        formatter::format_with_style(&english, FormatStyle::Terse).expect("English -> terse"),
        terse
    );

    // The two surfaces parse to the same AST and compile to the same bytes.
    assert_eq!(
        bytecode(&terse),
        bytecode(source),
        "terse output must preserve bytecode"
    );
    assert_eq!(
        bytecode(&english),
        bytecode(source),
        "English output must preserve bytecode"
    );
    assert_eq!(
        run_output(&terse).expect("terse output should run"),
        run_output(source).expect("source should run")
    );
    assert_eq!(
        run_output(&english).expect("English output should run"),
        run_output(source).expect("source should run")
    );
}

#[test]
fn edge_terse_formatter_preserves_comments_and_empty_input() {
    assert_eq!(
        formatter::format_with_style("", FormatStyle::Terse).expect("empty input"),
        ""
    );
    assert_eq!(
        formatter::format_with_style("// only a comment\n", FormatStyle::Terse)
            .expect("comment-only input"),
        "// only a comment\n"
    );

    let source = "\
// head
let x = 1 // set note
if x != 0 then // branch
    ret x // answer
end
";
    let terse = formatter::format_with_style(source, FormatStyle::Terse)
        .expect("terse formatting should succeed");
    assert!(terse.contains("// head"), "got:\n{}", terse);
    assert!(terse.contains("// set note"), "got:\n{}", terse);
    assert!(terse.contains("// branch"), "got:\n{}", terse);
    assert!(terse.contains("// answer"), "got:\n{}", terse);
    assert_eq!(
        formatter::format_with_style(&terse, FormatStyle::Terse).expect("idempotent terse"),
        terse
    );
    let english = formatter::format_with_style(&terse, FormatStyle::English)
        .expect("English formatting should succeed");
    assert!(
        english.contains("set x to 1 // set note"),
        "got:\n{}",
        english
    );
    assert!(
        english.contains("give back x // answer"),
        "got:\n{}",
        english
    );
    assert_eq!(
        formatter::format_with_style(&english, FormatStyle::Terse).expect("round trip"),
        terse
    );
}

#[test]
fn edge_mixed_assignment_delimiters_are_rejected_cleanly() {
    let invalid = [
        ("let x to 1\n", "cannot be mixed"),
        ("let x is 1\n", "cannot be mixed"),
        ("let x != 1\n", "cannot be mixed"),
        ("let x == 1\n", "'=='"),
        ("let obj.field to 1\n", "cannot be mixed"),
        ("let a, b to 1, 2\n", "cannot be mixed"),
        ("set x = 1\n", "cannot be mixed"),
        ("set x == 1\n", "cannot be mixed"),
        ("set x != 1\n", "cannot be mixed"),
        ("set x is 1\n", "cannot be mixed"),
        ("set obj.field = 1\n", "cannot be mixed"),
        ("set a, b = 1, 2\n", "cannot be mixed"),
        ("constant x = 1\n", "cannot be mixed"),
    ];

    for (source, expected) in invalid {
        let tokens = Lexer::tokenize(source).expect("malformed assignment must still lex");
        let error = parser::parse(tokens)
            .err()
            .unwrap_or_else(|| panic!("{:?} must be rejected, not parsed", source));
        assert!(
            matches!(error, Error::Parser(_, _)),
            "{:?} must fail in the parser, got {:?}",
            source,
            error
        );
        assert!(
            error.message().contains(expected),
            "{:?} must mention {:?}, got: {}",
            source,
            expected,
            error.message()
        );
        assert!(run_source(source).is_err(), "{:?} must not run", source);
        assert!(
            formatter::format_with_style(source, FormatStyle::Terse).is_err(),
            "{:?} must be refused by the formatter too",
            source
        );
    }

    // `=` and `==` are the same token kind, so only the token width can name
    // which spelling the writer used. The diagnostic must name that spelling:
    // telling a `set x == 1` writer about `=` sends them looking for a
    // character that is not on their line.
    let message_of = |source: &str| {
        parser::parse(Lexer::tokenize(source).expect("source must lex"))
            .expect_err("mixed delimiter must be rejected")
            .message()
            .to_string()
    };
    let single_equal = message_of("set x = 1\n");
    let double_equal = message_of("set x == 1\n");
    assert!(
        single_equal.contains("not '='"),
        "`set x = 1` must name '=', got: {}",
        single_equal
    );
    assert!(
        double_equal.contains("not '=='"),
        "`set x == 1` must name '==', got: {}",
        double_equal
    );
    assert_ne!(
        single_equal, double_equal,
        "the '=' and '==' diagnostics must be distinguishable"
    );
    assert!(
        message_of("set x != 1\n").contains("not '!='"),
        "`set x != 1` must name '!='"
    );
    assert!(
        message_of("set x is 1\n").contains("not 'is'"),
        "`set x is 1` must name 'is'"
    );
    assert!(
        message_of("let x == 1\n").contains("'=='"),
        "`let x == 1` must name '=='"
    );

    // The two unambiguous spellings remain accepted.
    assert!(run_source("set x to 1\n").is_ok());
    assert!(run_source("let x = 1\n").is_ok());
}

#[test]
fn edge_malformed_terse_assignment_forms_are_rejected() {
    let invalid = [
        "let x =\n",
        "let x = 1, 2\n",
        "let a, b = 1\n",
        "let a, a = 1, 2\n",
        "let x = = 1\n",
        "let x, 1 = 1, 2\n",
    ];
    for source in invalid {
        let tokens = Lexer::tokenize(source).expect("malformed assignment must still lex");
        assert!(
            parser::parse(tokens).is_err(),
            "{:?} must be a parse error, not a silently split statement",
            source
        );
    }
}

#[test]
fn edge_formatter_with_style_reuses_formatter_without_state_leak() {
    let mut formatter = Formatter::with_style(FormatStyle::Terse);
    assert_eq!(formatter.style(), FormatStyle::Terse);
    let first = formatter
        .format("set x to 1\n")
        .expect("terse formatting should succeed");
    assert_eq!(first, "let x = 1\n");

    formatter.set_style(FormatStyle::English);
    assert_eq!(formatter.style(), FormatStyle::English);
    let second = formatter
        .format(&first)
        .expect("English formatting should succeed");
    assert_eq!(second, "set x to 1\n", "previous output must not leak");
}

// ---------------------------------------------------------------------------
// `rb format --style=...`, through the binary
// ---------------------------------------------------------------------------

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn scratch_dir() -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/tmp/terse_style");
    fs::create_dir_all(&dir).expect("scratch directory should be creatable");
    dir
}

/// Runs `rb <args...> <file>` where the file contains `source`.
fn run_format(args: &[&str], source: &str) -> Run {
    static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let path = scratch_dir().join(format!(
        "terse-{}-{}.rb",
        std::process::id(),
        COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    fs::write(&path, source).expect("fixture should be writable");
    let out = Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(args)
        .arg(&path)
        .output()
        .expect("the rb binary should run");
    let _ = fs::remove_file(&path);
    Run {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

#[test]
fn edge_grammar_terse_productions_are_pinned_to_the_parser() {
    let grammar = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/GRAMMAR.md"))
        .expect("docs/GRAMMAR.md must be readable");
    for production in [
        "terse_assignment = 'let' identifier '=' expression",
        "| 'let' 'this' '=' expression",
        "| 'let' identifier ',' identifier { ',' identifier } '=' expression ',' expression { ',' expression }",
        "| 'let' identifier '.' identifier '=' expression",
        "| 'let' 'this' '.' identifier '=' expression",
        "| 'ret' [ expression ]",
    ] {
        assert!(
            grammar.contains(production),
            "docs/GRAMMAR.md must keep the terse production {:?}",
            production
        );
    }

    let source = "\
to update(rec)
    let x = 1
    let this = 6
    let a, b = 2, 3
    let rec.field = 4
    let this.field = 5
    ret x + a + b + this
end
";
    parser::parse(Lexer::tokenize(source).expect("documented terse forms must lex"))
        .expect("every documented terse production must parse");
}

#[test]
fn edge_terse_unary_assignment_operands_round_trip() {
    let english = "\
to pick(flag)
    set value to -1
    set inverse to not flag
    if inverse then
        give back value
    end
    give back 0
end
say pick(yes)
say pick(no)
";
    let terse = "\
to pick(flag)
    let value = -1
    let inverse = !flag
    if inverse then
        ret value
    end
    ret 0
end
say pick(yes)
say pick(no)
";
    assert_same_behavior(english, terse, "unary assignment operands");
    assert_eq!(
        run_output(terse).expect("terse unary assignment program should run"),
        vec!["0".to_string(), "-1".to_string()]
    );
    let formatted = formatter::format_with_style(english, FormatStyle::Terse)
        .expect("terse formatting should succeed");
    assert!(formatted.contains("let value = -1"), "got:\n{}", formatted);
    assert!(
        formatted.contains("let inverse = !flag"),
        "got:\n{}",
        formatted
    );
    assert_same_behavior(english, &formatted, "formatted unary assignments");
}

#[test]
fn edge_terse_property_targets_with_mixed_delimiters_are_rejected() {
    let invalid = [
        ("let rec.field to 1\n", "cannot be mixed"),
        ("let this.field to 1\n", "cannot be mixed"),
        ("set rec.field = 1\n", "cannot be mixed"),
        ("set this.field = 1\n", "cannot be mixed"),
    ];
    for (source, expected) in invalid {
        let tokens = Lexer::tokenize(source).expect("mixed property form must lex");
        let error = parser::parse(tokens)
            .err()
            .unwrap_or_else(|| panic!("{:?} must be rejected, not parsed", source));
        assert!(
            matches!(error, Error::Parser(_, _)),
            "{:?} must fail in the parser, got {:?}",
            source,
            error
        );
        assert!(
            error.message().contains(expected),
            "{:?} must mention {:?}, got: {}",
            source,
            expected,
            error.message()
        );
        assert!(
            formatter::format_with_style(source, FormatStyle::Terse).is_err(),
            "{:?} must be refused by the formatter too",
            source
        );
    }
}

#[test]
fn cli_format_style_options_and_checks() {
    let english_source = "set x to 1\ngive back x\n";
    let terse_expected = "let x = 1\nret x\n";

    let default = run_format(&["format"], english_source);
    assert_eq!(default.code, 0, "stderr: {}", default.stderr);
    assert_eq!(default.stdout, english_source);

    let terse = run_format(&["format", "--style=terse"], english_source);
    assert_eq!(terse.code, 0, "stderr: {}", terse.stderr);
    assert_eq!(terse.stdout, terse_expected);

    let compact = run_format(&["format", "--style=compact"], english_source);
    assert_eq!(compact.code, 0, "stderr: {}", compact.stderr);
    assert_eq!(compact.stdout, terse_expected);

    let spaced = run_format(&["format", "--style", "terse"], english_source);
    assert_eq!(spaced.code, 0, "stderr: {}", spaced.stderr);
    assert_eq!(spaced.stdout, terse_expected);

    let explicit_english = run_format(&["format", "--style=english"], english_source);
    assert_eq!(
        explicit_english.code, 0,
        "stderr: {}",
        explicit_english.stderr
    );
    assert_eq!(explicit_english.stdout, english_source);

    let canonical = run_format(&["format", "--style=canonical"], english_source);
    assert_eq!(canonical.code, 0, "stderr: {}", canonical.stderr);
    assert_eq!(canonical.stdout, english_source);

    // The check compares against the selected style, not always English.
    let check_clean = run_format(&["format", "--style=terse", "--check"], terse_expected);
    assert_eq!(
        check_clean.code, 0,
        "stdout: {} stderr: {}",
        check_clean.stdout, check_clean.stderr
    );
    assert_eq!(check_clean.stdout, "");

    let check_dirty = run_format(&["format", "--check", "--style=terse"], english_source);
    assert_eq!(check_dirty.code, 1);
    assert!(
        check_dirty.stdout.contains("File would be reformatted"),
        "got: {}",
        check_dirty.stdout
    );

    let check_english_dirty = run_format(&["format", "--style=english", "--check"], terse_expected);
    assert_eq!(check_english_dirty.code, 1);
    assert!(
        check_english_dirty
            .stdout
            .contains("File would be reformatted"),
        "got: {}",
        check_english_dirty.stdout
    );

    // A file named before the flags is still accepted.
    let path = scratch_dir().join(format!("terse-order-{}.rb", std::process::id()));
    fs::write(&path, english_source).expect("fixture should be writable");
    let out = Command::new(env!("CARGO_BIN_EXE_rb"))
        .args([
            "format",
            path.to_str().expect("utf-8 path"),
            "--style=terse",
        ])
        .output()
        .expect("the rb binary should run");
    let _ = fs::remove_file(&path);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), terse_expected);
}

#[test]
fn edge_cli_format_rejects_unknown_style_and_malformed_source() {
    let source = "set x to 1\n";

    let bad_style = run_format(&["format", "--style=loose"], source);
    assert_eq!(bad_style.code, 1);
    assert_eq!(bad_style.stdout, "");
    assert!(
        bad_style.stderr.contains("Unknown format style 'loose'"),
        "got: {}",
        bad_style.stderr
    );

    let unknown_flag = run_format(&["format", "--compact"], source);
    assert_eq!(unknown_flag.code, 1);
    assert_eq!(unknown_flag.stdout, "");
    assert!(
        unknown_flag.stderr.contains("does not take --compact"),
        "got: {}",
        unknown_flag.stderr
    );

    let missing_value = Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(["format", "--style"])
        .output()
        .expect("the rb binary should run");
    assert_eq!(missing_value.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&missing_value.stderr).contains("--style needs a value"),
        "got: {}",
        String::from_utf8_lossy(&missing_value.stderr)
    );

    let malformed = run_format(&["format", "--style=terse"], "let x to 1\n");
    assert_eq!(malformed.code, 1);
    assert_eq!(malformed.stdout, "");
    assert!(
        malformed.stderr.contains("Format error"),
        "got: {}",
        malformed.stderr
    );
}

#[test]
fn edge_cli_format_end_of_options_accepts_dash_prefixed_file() {
    let dir = scratch_dir();
    let name = format!("-draft-{}.rb", std::process::id());
    let path = dir.join(&name);
    fs::write(&path, "set x to 1\n").expect("fixture should be writable");
    let out = Command::new(env!("CARGO_BIN_EXE_rb"))
        .current_dir(&dir)
        .args(["format", "--style=terse", "--", &name])
        .output()
        .expect("the rb binary should run");
    let _ = fs::remove_file(&path);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "let x = 1\n");
}

#[test]
fn edge_terse_return_of_expect_expression_round_trips_and_fails_on_mismatch() {
    let english = "\
to checked()
    give back expect 1 + 1 to be 2
end
say checked()
";
    let terse = "\
to checked()
    ret expect 1 + 1 to be 2
end
say checked()
";
    assert_same_behavior(english, terse, "returned expect expression");
    assert_eq!(
        run_output(terse).expect("a passing returned `expect` must run"),
        vec!["nothing".to_string()],
        "a passing `expect` returns nothing"
    );
    assert_eq!(
        run_bytecode_output(terse).expect("the bytecode VM must run a returned `expect`"),
        vec!["nothing".to_string()],
        "both VMs must give a passing returned `expect` the value nothing"
    );

    // The return must be one statement holding the expectation, not a valueless
    // `ret` followed by a separate reachable/unreachable assertion statement.
    let tokens = Lexer::tokenize(terse).expect("terse returned expect must lex");
    let ast = parser::parse(tokens).expect("terse returned expect must parse");
    let body = ast
        .statements
        .iter()
        .find_map(|stmt| match &stmt.statement {
            parser::Statement::Function { name, body, .. } if name == "checked" => Some(body),
            _ => None,
        })
        .expect("the function declaration must be in the AST");
    assert_eq!(
        body.len(),
        1,
        "`ret expect ...` must build one GiveBack statement, got: {body:?}"
    );
    assert!(
        matches!(
            &body[0].statement,
            parser::Statement::GiveBack(Some(parser::Expr::Expect { .. }))
        ),
        "`ret expect ...` must return the Expect expression, got: {:?}",
        body[0].statement
    );

    // Both formatter directions carry the returned expectation unchanged.
    let formatted_terse = formatter::format_with_style(english, FormatStyle::Terse)
        .expect("terse formatting of a returned expect should succeed");
    assert!(
        formatted_terse.contains("    ret expect 1 + 1 to be 2\n"),
        "got:\n{}",
        formatted_terse
    );
    assert_same_behavior(english, &formatted_terse, "formatted returned expect");
    let formatted_english = formatter::format_with_style(&formatted_terse, FormatStyle::English)
        .expect("English formatting of a terse returned expect should succeed");
    assert!(
        formatted_english.contains("    give back expect 1 + 1 to be 2\n"),
        "got:\n{}",
        formatted_english
    );
    assert_eq!(
        formatter::format_with_style(&formatted_terse, FormatStyle::Terse)
            .expect("terse formatting should be idempotent"),
        formatted_terse,
        "terse returned expect formatting must be stable"
    );

    // A failing expectation returned from the function must fail the run on
    // both engines, not silently return nothing.
    let mismatch = "\
to bad()
    ret expect 1 to be 2
end
say bad()
";
    let tree_error = run_output(mismatch).expect_err("a returned failing expect must fail the run");
    let byte_error =
        run_bytecode_output(mismatch).expect_err("bytecode must also fail the returned expect");
    assert!(
        matches!(tree_error, Error::Runtime(_, _)),
        "got {tree_error:?}"
    );
    assert!(
        matches!(byte_error, Error::Runtime(_, _)),
        "got {byte_error:?}"
    );
    assert!(
        tree_error.message().contains('1') && tree_error.message().contains('2'),
        "the failure must name both compared values, got: {}",
        tree_error.message()
    );

    // An `expect` is usable in any expression position too, and both engines
    // give it the value nothing.
    let value_use = "set result to expect 1 to be 1\nsay result\n";
    assert_eq!(
        run_output(value_use).expect("an expect value in a set must run"),
        vec!["nothing".to_string()]
    );
    assert_eq!(
        run_bytecode_output(value_use).expect("bytecode must run an expect value in a set"),
        vec!["nothing".to_string()]
    );
}

#[test]
fn edge_terse_this_multi_target_is_rejected() {
    for source in [
        "let this, b = 1, 2\n",
        "to update()\n    let this, b = 1, 2\nend\n",
    ] {
        let error = parser::parse(Lexer::tokenize(source).expect("the source must lex"))
            .expect_err("`let this` with a comma must be refused");
        assert!(
            matches!(error, Error::Parser(_, _)),
            "{source:?} must be a clean parser error, got {error:?}"
        );
        assert!(
            error.message().contains("this"),
            "the diagnostic must name `this`, got: {}",
            error.message()
        );

        let format_error = formatter::format_with_style(source, FormatStyle::Terse)
            .expect_err("the formatter must refuse the same shape");
        assert!(
            format_error.contains("Parser error") && format_error.contains("this"),
            "{source:?} must fail in the formatter's parser too, got {format_error:?}"
        );
    }
}

#[test]
fn edge_terse_formats_this_multi_target_with_english_spelling_and_reparses() {
    // The English parser accepts `this` as the first target of a multiple
    // assignment, while the terse parser refuses `let this, b = …`. Formatting
    // the accepted English AST must therefore stay re-parseable in terse mode:
    // this shape keeps the English `set … to` spelling instead of emitting a
    // `let` form its own parser rejects.
    let source = "\
to assign_this(b)
    set this, b to 1, 2
    give back b
end
";
    let terse = formatter::format_with_style(source, FormatStyle::Terse)
        .expect("terse formatting should succeed");
    assert!(
        terse.contains("    set this, b to 1, 2\n"),
        "a multi-target assignment naming `this` must keep the English spelling, got:\n{}",
        terse
    );
    assert!(
        !terse.contains("let this, b"),
        "terse output must not emit `let this, … =`, which the parser refuses; got:\n{}",
        terse
    );
    assert!(
        terse.contains("    ret b\n"),
        "the rest of the function still formats tersely, got:\n{}",
        terse
    );

    parser::parse(Lexer::tokenize(&terse).expect("the formatted terse source must lex"))
        .expect("the formatter's terse output must parse back");
    assert_eq!(
        formatter::format_with_style(&terse, FormatStyle::Terse).expect("terse twice"),
        terse,
        "the fallback spelling must be idempotent in terse style"
    );
    let english = formatter::format_with_style(&terse, FormatStyle::English)
        .expect("English formatting should succeed");
    assert!(
        english.contains("    set this, b to 1, 2\n"),
        "got:\n{}",
        english
    );
    assert_eq!(
        formatter::format(source).expect("default formatting should succeed"),
        english,
        "the terse fallback and the default formatter must agree on this shape"
    );
}

#[test]
fn edge_let_followed_by_a_literal_stays_an_ordinary_identifier() {
    // `let` is not a reserved word. Only `let` followed by a same-line target
    // name is the terse assignment; a literal after `let` belongs to the
    // expression parser, where `let` is the ordinary variable it has always
    // been, rather than being turned into a terse-assignment diagnostic.
    let source = "\
set let to 4
say let
let 5
let \"text\"
let yes
let nothing
";
    assert_eq!(
        run_output(source).expect("`let` followed by a literal must parse and run"),
        vec!["4".to_string()],
        "the expression statements leave `let` as the ordinary variable it was"
    );
    assert_eq!(
        run_bytecode_output(source).expect("the same program must run on bytecode"),
        vec!["4".to_string()],
        "both VMs must read `let` followed by a literal as the ordinary variable"
    );
    for literal in ["5", "\"text\"", "yes", "nothing"] {
        let only = format!("set let to 4\nsay let\nlet {literal}\n");
        assert!(
            parser::parse(Lexer::tokenize(&only).expect("source must lex")).is_ok(),
            "`let {literal}` must parse as the variable `let` followed by a literal, \
             not as a terse assignment"
        );
        assert!(run_source(&only).is_ok(), "`let {literal}` must run");
    }
}

#[test]
fn edge_cli_format_diagnostics_and_help_name_every_accepted_style_alias() {
    let bad_style = run_format(&["format", "--style=loose"], "set x to 1\n");
    assert_eq!(bad_style.code, 1);
    for spelling in ["english", "canonical", "terse", "compact"] {
        assert!(
            bad_style.stderr.contains(spelling),
            "unknown-style diagnostic must name accepted alias {spelling:?}, got: {}",
            bad_style.stderr
        );
    }

    let out = Command::new(env!("CARGO_BIN_EXE_rb"))
        .args(["help"])
        .output()
        .expect("the rb binary should run");
    assert_eq!(out.status.code(), Some(0));
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(
        help.contains("--style=english|canonical|terse|compact"),
        "help must list every accepted style alias, got:\n{}",
        help
    );
}

#[test]
fn edge_terse_format_keeps_annotated_assignment_english() {
    let source = "set count : number to 1\nsay count\n";
    let english = formatter::format_with_style(source, FormatStyle::English)
        .expect("English formatting must succeed");
    let terse = formatter::format_with_style(source, FormatStyle::Terse)
        .expect("terse formatting must succeed");
    assert_eq!(
        terse, english,
        "a binding annotation has no terse spelling, so terse mode must keep the English form"
    );
    assert!(
        terse.contains(": number"),
        "the annotation must survive formatting, got:\n{terse}"
    );
    assert_eq!(
        run_output(&terse).expect("formatted source must parse and run"),
        vec!["1".to_string()],
        "the formatted annotated program must keep its behaviour"
    );
    assert_eq!(
        formatter::format_with_style(&terse, FormatStyle::Terse)
            .expect("terse formatting must be idempotent"),
        terse,
        "terse formatting must be idempotent for the English fallback"
    );
}

#[test]
fn edge_give_back_expect_operands_are_analyzed() {
    let invalid = [
        "to f()\n    give back expect undefined_name to be 1\nend\n",
        "to f()\n    give back expect 1 to be undefined_name\nend\n",
    ];
    for source in invalid {
        let tokens = Lexer::tokenize(source).expect("the source must lex");
        let ast = parser::parse(tokens).expect("the source must parse");
        let error = analyzer::analyze(&ast)
            .expect_err("an undefined name in either expect operand must fail analysis");
        assert!(
            error
                .message()
                .contains("Unknown variable 'undefined_name'"),
            "the analyzer must reject the undefined operand by name:\n{source}\ngot: {}",
            error.message()
        );
    }
}

#[test]
fn edge_terse_ret_expect_operands_are_analyzed() {
    let invalid = [
        "to f()\n    ret expect undefined_name to be 1\nend\n",
        "to f()\n    ret expect 1 to be undefined_name\nend\n",
    ];
    for source in invalid {
        let tokens = Lexer::tokenize(source).expect("the source must lex");
        let ast = parser::parse(tokens).expect("the source must parse");
        let error = analyzer::analyze(&ast)
            .expect_err("an undefined name in either expect operand must fail analysis");
        assert!(
            error
                .message()
                .contains("Unknown variable 'undefined_name'"),
            "the analyzer must reject the undefined operand by name:\n{source}\ngot: {}",
            error.message()
        );
    }
}

#[test]
fn edge_expect_operands_of_assigned_and_bound_values_agree() {
    let invalid =
        "to f()\n    set result to expect undefined_name to be 1\n    give back result\nend\n";
    let tokens = Lexer::tokenize(invalid).expect("the source must lex");
    let ast = parser::parse(tokens).expect("the source must parse");
    let error = analyzer::analyze(&ast)
        .expect_err("an undefined name in an assigned expect operand must fail analysis");
    assert!(
        error
            .message()
            .contains("Unknown variable 'undefined_name'"),
        "the analyzer must reject the undefined operand by name, got: {}",
        error.message()
    );

    let valid = "to f(x)\n    give back expect x to be 1\nend\nsay f(1)\n";
    let tokens = Lexer::tokenize(valid).expect("the valid source must lex");
    let ast = parser::parse(tokens).expect("the valid source must parse");
    analyzer::analyze(&ast).expect("a returned expectation over bound names must analyze");
}
