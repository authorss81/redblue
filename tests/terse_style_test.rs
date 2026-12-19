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
        "let 1 = 2\n",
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
