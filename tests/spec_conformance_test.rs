//! Formal spec conformance corpus and differential property suite (phase-200).
//!
//! The conformance corpus is organised into six categories — lexer, parser,
//! control flow, standard library, object model and errors. Every category
//! combines hand-written curated cases with a deterministic expansion that
//! derives its programs from a fixed enumeration (never a clock, random seed,
//! environment variable or filesystem walk).
//!
//! Each case carries both its source and the answer the specification requires.
//! The suite runs every case through:
//!
//! * the tree-walking interpreter (`common::vm::tree_walk`),
//! * the bytecode compiler plus VM (`common::vm::bytecode`), and
//! * for a deterministic sample of each category and every curated case, the
//!   real CLI engines `rb run` and `rb compile` + `rb vm`.
//!
//! Agreement is checked as *data*: printed lines, returned values, failure
//! labels, messages and source positions, respecting the documented per-engine
//! column-format limit. The formatter and analyzer are exercised over the same
//! corpus so a frontend rewrite cannot silently drop a construct the engines
//! accept.
//!
//! The `edge_*` tests below inject deliberate mismatches into otherwise
//! agreeing outcomes and assert that the comparator reports the divergence.
//! Without them, a comparator that always returned `Ok(())` would let the whole
//! suite pass while proving nothing.

mod common {
    #[path = "vm.rs"]
    pub mod vm;
}

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use common::vm::{self, Failure, Outcome, Typed};

/// Phase-200's roadmap evidence calls for a 10,000-case conformance suite.
const MIN_TOTAL_CASES: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Category {
    Lexer,
    Parser,
    ControlFlow,
    Stdlib,
    Oop,
    Errors,
}

impl Category {
    const ALL: [Category; 6] = [
        Category::Lexer,
        Category::Parser,
        Category::ControlFlow,
        Category::Stdlib,
        Category::Oop,
        Category::Errors,
    ];

    fn name(self) -> &'static str {
        match self {
            Category::Lexer => "lexer",
            Category::Parser => "parser",
            Category::ControlFlow => "control-flow",
            Category::Stdlib => "stdlib",
            Category::Oop => "object-model",
            Category::Errors => "errors",
        }
    }
}

/// The answer the specification requires for one conformance program.
#[derive(Debug, Clone, PartialEq)]
enum Expected {
    /// The program succeeds, prints exactly these lines, and returns `value`.
    Output { output: Vec<String>, value: Typed },
    /// The program is refused with this public error label, optional message,
    /// optional expected stdout (for a program that prints before failing), and
    /// optional expected source position.
    Failure {
        label: &'static str,
        message: Option<String>,
        output: Vec<String>,
        /// What the CLI engines actually write to stdout before failing.
        /// `say` output emitted before the failing statement reaches stdout on
        /// both `rb run` and `rb vm`, so a print-then-fail program keeps its
        /// pre-failure lines here.
        cli_output: Vec<String>,
        position: Option<(usize, usize)>,
    },
}

#[derive(Debug, Clone, PartialEq)]
struct Case {
    category: Category,
    name: String,
    source: String,
    expected: Expected,
    curated: bool,
}

fn ok_case(
    category: Category,
    name: impl Into<String>,
    source: impl Into<String>,
    expected: Vec<String>,
    curated: bool,
) -> Case {
    Case {
        category,
        name: name.into(),
        source: source.into(),
        expected: Expected::Output {
            output: expected,
            value: Typed::Nothing,
        },
        curated,
    }
}

fn curated(category: Category, name: &str, source: &str, expected: &[&str]) -> Case {
    ok_case(category, name, source, lines(expected), true)
}

/// A curated success case that also pins the (possibly unprinted) returned value.
fn curated_value(
    category: Category,
    name: &str,
    source: &str,
    expected: &[&str],
    value: Typed,
) -> Case {
    Case {
        category,
        name: name.to_string(),
        source: source.to_string(),
        expected: Expected::Output {
            output: lines(expected),
            value,
        },
        curated: true,
    }
}

fn err_case(
    category: Category,
    name: impl Into<String>,
    source: impl Into<String>,
    label: &'static str,
    message: Option<&str>,
    curated: bool,
) -> Case {
    Case {
        category,
        name: name.into(),
        source: source.into(),
        expected: Expected::Failure {
            label,
            message: message.map(str::to_string),
            output: Vec::new(),
            cli_output: Vec::new(),
            position: None,
        },
        curated,
    }
}

fn err_case_at(
    category: Category,
    name: impl Into<String>,
    source: impl Into<String>,
    label: &'static str,
    message: Option<&str>,
    position: (usize, usize),
    curated: bool,
) -> Case {
    Case {
        category,
        name: name.into(),
        source: source.into(),
        expected: Expected::Failure {
            label,
            message: message.map(str::to_string),
            output: Vec::new(),
            cli_output: Vec::new(),
            position: Some(position),
        },
        curated,
    }
}

fn curated_err(
    category: Category,
    name: &str,
    source: &str,
    label: &'static str,
    message: Option<&str>,
    position: (usize, usize),
) -> Case {
    err_case_at(category, name, source, label, message, position, true)
}

fn curated_err_with_output(
    category: Category,
    name: &str,
    source: &str,
    label: &'static str,
    message: Option<&str>,
    output: &[&str],
    position: (usize, usize),
) -> Case {
    Case {
        category,
        name: name.to_string(),
        source: source.to_string(),
        expected: Expected::Failure {
            label,
            message: message.map(str::to_string),
            output: lines(output),
            cli_output: lines(output),
            position: Some(position),
        },
        curated: true,
    }
}

fn lines(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

fn owned_lines(items: &[String]) -> Vec<String> {
    items.to_vec()
}

fn yesno(value: bool) -> String {
    if value { "yes" } else { "no" }.to_string()
}

/// Renders an integer list the way `Value`'s `Display` prints it.
fn int_list(items: &[i64]) -> String {
    let rendered: Vec<String> = items.iter().map(ToString::to_string).collect();
    format!("[{}]", rendered.join(", "))
}

/// Escapes text so it can be embedded inside a Redblue string literal.
fn escape_redblue_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

fn cases_for(category: Category) -> Vec<Case> {
    let mut cases = curated_cases(category);
    cases.extend(generated_cases(category));
    // Every generated case is deterministic and owns a unique name; a clashing
    // name would hide one case behind another in any reported failure.
    for case in &cases {
        assert_eq!(
            case.category, category,
            "case {} landed in the wrong category",
            case.name
        );
    }
    cases
}

fn curated_cases(category: Category) -> Vec<Case> {
    match category {
        Category::Lexer => lexer_curated(),
        Category::Parser => parser_curated(),
        Category::ControlFlow => control_flow_curated(),
        Category::Stdlib => stdlib_curated(),
        Category::Oop => oop_curated(),
        Category::Errors => errors_curated(),
    }
}

fn generated_cases(category: Category) -> Vec<Case> {
    match category {
        Category::Lexer => generated_lexer(),
        Category::Parser => generated_parser(),
        Category::ControlFlow => generated_control_flow(),
        Category::Stdlib => generated_stdlib(),
        Category::Oop => generated_oop(),
        Category::Errors => generated_errors(),
    }
}

// ---------------------------------------------------------------------------
// Curated cases: one readable program per documented construct.
// ---------------------------------------------------------------------------

fn lexer_curated() -> Vec<Case> {
    vec![
        curated(
            Category::Lexer,
            "lex_curated_literals",
            "say 0\nsay -7\nsay 3.5\nsay \"text\"\nsay yes\nsay no\nsay nothing\n",
            &["0", "-7", "3.5", "text", "yes", "no", "nothing"],
        ),
        curated(
            Category::Lexer,
            "lex_curated_comments",
            "// header comment\nsay \"after\" // trailing comment\n\n// another\nsay \"second\"\n",
            &["after", "second"],
        ),
        curated(
            Category::Lexer,
            "lex_curated_escapes",
            "say length(\"a\\nb\")\nsay length(\"a\\\"b\")\nsay length(\"a\\\\b\")\nsay \"caf\\u00e9\"\n",
            &["3", "3", "3", "café"],
        ),
        curated(
            Category::Lexer,
            "lex_curated_interpolation",
            "set name to \"世界\"\nsay \"hi {name}: {1 + 2 * 3}\"\n",
            &["hi 世界: 7"],
        ),
        curated(
            Category::Lexer,
            "lex_curated_trailing_commas",
            "set xs to [1, 2, 3,]\nset r to {a: 1, b: 2,}\nsay length(xs)\nsay r.a + r.b\n",
            &["3", "3"],
        ),
        curated(
            Category::Lexer,
            "lex_curated_numbers",
            "say 1e-3\nsay 1e+5\nsay -0.0\nsay 0.1 + 0.2\n",
            &["0.001", "100000", "0", "0.30000000000000004"],
        ),
        curated(
            Category::Lexer,
            "lex_curated_unicode_lengths",
            "say length(\"e\\u0301\")\nsay length(\"世界\")\nsay length(\"🎉\")\nsay length(\"שלום\")\n",
            &["2", "2", "1", "4"],
        ),
        curated(
            Category::Lexer,
            "lex_curated_bom_crlf",
            "\u{FEFF}say \"crlf\"\r\nsay 1 + 2\r\n",
            &["crlf", "3"],
        ),
        curated_value(
            Category::Lexer,
            "lex_curated_unprinted_return_value",
            "set x to 2 + 3\nsay \"ok\"\nx * 10\n",
            &["ok"],
            Typed::Number(50.0),
        ),
    ]
}

fn parser_curated() -> Vec<Case> {
    vec![
        curated(
            Category::Parser,
            "parse_curated_precedence",
            "say 2 + 3 * 4\nsay (2 + 3) * 4\nsay 20 / 5 / 2\nsay 10 - 3 - 2\nsay 2 * 3 + 4 * 5\n",
            &["14", "20", "2", "5", "26"],
        ),
        curated(
            Category::Parser,
            "parse_curated_symbol_comparisons",
            "say 3 < 5\nsay 5 <= 5\nsay 5 > 7\nsay 7 >= 7\nsay 3 == 3\nsay 3 != 4\n",
            &["yes", "yes", "no", "yes", "yes", "yes"],
        ),
        curated(
            Category::Parser,
            "parse_curated_word_comparisons",
            "say 5 is greater than 3\nsay 5 is less than or equal to 5\nsay 3 is 3\nsay 3 is not 4\n",
            &["yes", "yes", "yes", "yes"],
        ),
        curated(
            Category::Parser,
            "parse_curated_nested_literals",
            "set xs to [1, [2, 3,], {a: 4,},]\nsay xs[1][1]\nsay xs[2].a\nsay length(xs)\n",
            &["3", "4", "3"],
        ),
        curated(
            Category::Parser,
            "parse_curated_closures",
            "set scale to 3\nto scaled(x)\n    give back x * scale\nend\nto outer(a)\n    to inner(b)\n        give back a + b\n    end\n    give back inner(1)\nend\nsay scaled(4)\nsay outer(10)\n",
            &["12", "11"],
        ),
        curated(
            Category::Parser,
            "parse_curated_when_matches",
            "when 5 matches 5 then\n    say \"five\"\notherwise\n    say \"other\"\nend\nwhen [1, 2] matches [a, b] then\n    say a + b\notherwise\n    say \"no\"\nend\n",
            &["five", "3"],
        ),
        curated(
            Category::Parser,
            "parse_curated_boolean_words",
            "say yes and no\nsay yes or no\nsay not yes\nif not no then\n    say \"ok\"\nend\n",
            &["no", "yes", "no", "ok"],
        ),
        curated(
            Category::Parser,
            "parse_curated_unary_grouping",
            "set x to 5\nsay -x\nsay -(x + 1)\nsay 2 * -x\n",
            &["-5", "-6", "-10"],
        ),
        curated_value(
            Category::Parser,
            "parse_curated_unprinted_return_value",
            "set total to 2 + 3 * 4\nsay \"ok\"\ntotal\n",
            &["ok"],
            Typed::Number(14.0),
        ),
    ]
}

fn control_flow_curated() -> Vec<Case> {
    vec![
        curated(
            Category::ControlFlow,
            "cf_curated_if_chain",
            "to classify(n)\n    if n < 0 then\n        give back \"negative\"\n    else if n == 0 then\n        give back \"zero\"\n    else\n        give back \"positive\"\n    end\nend\nsay classify(-3)\nsay classify(0)\nsay classify(7)\n",
            &["negative", "zero", "positive"],
        ),
        curated(
            Category::ControlFlow,
            "cf_curated_while_and_repeat",
            "set n to 0\nwhile n < 3\n    set n to n + 1\nend\nsay n\nset m to 0\nrepeat\n    set m to m + 1\nuntil m == 3\nsay m\n",
            &["3", "3"],
        ),
        curated(
            Category::ControlFlow,
            "cf_curated_for_each",
            "set total to 0\nfor each i from 1 to 4\n    set total to total + i\nend\nsay total\nfor each i in [1, 2, 3, 4]\n    if i is 2 then\n        skip\n    end\n    if i is 4 then\n        break\n    end\n    say i\nend\n",
            &["10", "1", "3"],
        ),
        curated(
            Category::ControlFlow,
            "cf_curated_try_finally",
            "set caught to no\ntry\n    set bad to 1 / 0\ncatch error\n    set caught to yes\n    say \"caught\"\nfinally\n    say \"cleanup\"\nend\nsay caught\n",
            &["caught", "cleanup", "yes"],
        ),
        curated(
            Category::ControlFlow,
            "cf_curated_unless",
            "unless no then\n    say \"unless\"\nend\n",
            &["unless"],
        ),
        curated(
            Category::ControlFlow,
            "cf_curated_range_by",
            "set total to 0\nfor each i from 0 to 6 by 2\n    say i\n    set total to total + i\nend\nsay total\n",
            &["0", "2", "4", "6", "12"],
        ),
        curated(
            Category::ControlFlow,
            "cf_curated_when_patterns",
            "when 3 matches 3 then\n    say \"three\"\notherwise\n    say \"other\"\nend\nwhen [1, 2, 3] matches [a, b] then\n    say \"two\"\notherwise\n    say \"not two\"\nend\nwhen [1, 2] matches [a, b] then\n    say a + b\notherwise\n    say \"no\"\nend\n",
            &["three", "not two", "3"],
        ),
        curated(
            Category::ControlFlow,
            "cf_curated_recursion",
            "to fact(n)\n    if n <= 1 then\n        give back 1\n    else\n        give back n * fact(n - 1)\n    end\nend\nsay fact(5)\n",
            &["120"],
        ),
        curated(
            Category::ControlFlow,
            "cf_curated_nested_loops",
            "set total to 0\nfor each i from 1 to 3\n    for each j from 1 to 3\n        set total to total + i * j\n    end\nend\nsay total\n",
            &["36"],
        ),
        curated_value(
            Category::ControlFlow,
            "cf_curated_unprinted_return_value",
            "set total to 0\nfor each i from 1 to 4\n    set total to total + i\nend\nsay total\ntotal == 10\n",
            &["10"],
            Typed::YesNo(true),
        ),
    ]
}

fn stdlib_curated() -> Vec<Case> {
    vec![
        curated(
            Category::Stdlib,
            "std_curated_text",
            "say uppercase(\"ab\")\nsay lowercase(\"AB\")\nsay trim(\"  x  \")\nsay contains(\"hello\", \"ell\")\nsay starts_with(\"hello\", \"he\")\nsay ends_with(\"hello\", \"lo\")\nsay replace(\"a-b-a\", \"a\", \"x\")\n",
            &["AB", "ab", "x", "yes", "yes", "yes", "x-b-x"],
        ),
        curated(
            Category::Stdlib,
            "std_curated_split_join",
            "say join(split(\"a,b,c\", \",\"), \"|\")\nsay length(split(\"\", \",\"))\nsay length(join([], \",\"))\n",
            &["a|b|c", "1", "0"],
        ),
        curated(
            Category::Stdlib,
            "std_curated_json",
            "import json\nset r to json.parse(\"{\\\"a\\\": 1, \\\"b\\\": [2, 3]}\")\nsay r.a\nsay r.b[1]\nset roundtrip to json.parse(json.stringify(r))\nsay roundtrip.a\nsay roundtrip.b[0]\nsay roundtrip.b[1]\n",
            &["1", "3", "1", "2", "3"],
        ),
        curated(
            Category::Stdlib,
            "std_curated_csv",
            "import csv\nset rows to csv.parse(\"a,b\\n1,2\")\nsay rows[0][0]\nsay rows[1][1]\nset roundtrip to csv.parse(csv.stringify(rows))\nsay roundtrip[1][0]\n",
            &["a", "2", "1"],
        ),
        curated(
            Category::Stdlib,
            "std_curated_list",
            "say [1, 2, 3]\nsay push([1, 2], 3)\nsay reverse([1, 2, 3])\nsay sort([3, 1, 2])\nsay length(push([], 1))\n",
            &["[1, 2, 3]", "[1, 2, 3]", "[3, 2, 1]", "[1, 2, 3]", "1"],
        ),
        curated(
            Category::Stdlib,
            "std_curated_math",
            "say abs(-4)\nsay floor(2.9)\nsay ceil(2.1)\nsay round(2.4)\nsay sqrt(9)\nsay pow(2, 10)\nsay 7 / 2\nsay 7 % 3\n",
            &["4", "2", "3", "2", "3", "1024", "3.5", "1"],
        ),
        curated(
            Category::Stdlib,
            "std_curated_type_predicates",
            "say is_number(1)\nsay is_number(\"1\")\nsay is_text(\"x\")\nsay is_text(1)\nsay is_list([1])\nsay is_list(\"x\")\nsay is_record({a: 1})\nsay is_record([1])\n",
            &["yes", "no", "yes", "no", "yes", "no", "yes", "no"],
        ),
        curated(
            Category::Stdlib,
            "std_curated_bytes",
            "set b to bytes.from_text(\"hé\")\nsay length(b)\nsay bytes.text(b)\n",
            &["3", "hé"],
        ),
        curated(
            Category::Stdlib,
            "std_curated_encodings",
            "import hex\nimport base64\nsay hex.encode(\"hi\")\nsay hex.decode(\"6869\")\nsay base64.encode(\"hi\")\nsay base64.decode(\"aGk=\")\n",
            &["6869", "[104, 105]", "aGk=", "[104, 105]"],
        ),
        curated_value(
            Category::Stdlib,
            "std_curated_unprinted_return_value",
            "say \"ok\"\nsort([3, 1, 2])\n",
            &["ok"],
            Typed::List(vec![
                Typed::Number(1.0),
                Typed::Number(2.0),
                Typed::Number(3.0),
            ]),
        ),
    ]
}

fn oop_curated() -> Vec<Case> {
    vec![
        curated(
            Category::Oop,
            "oop_curated_greeter",
            "object Greeter\n    has name default \"world\"\n    to can greet(greeting)\n        give back greeting + \", \" + this.name\n    end\nend\nset Greeter.name to \"Ada\"\nsay Greeter.greet(\"hello\")\n",
            &["hello, Ada"],
        ),
        curated(
            Category::Oop,
            "oop_curated_override",
            "object Person\n    to can role()\n        give back \"person\"\n    end\nend\nobject Employee extends Person\n    to can role()\n        give back \"employee\"\n    end\nend\nsay Employee.role()\nsay Person.role()\n",
            &["employee", "person"],
        ),
        curated(
            Category::Oop,
            "oop_curated_three_levels",
            "object One\n    has a default 1\n    to can who()\n        give back \"one\"\n    end\nend\nobject Two extends One\n    has b default 2\nend\nobject Three extends Two\n    has c default 3\nend\nsay Three.a\nsay Three.b\nsay Three.c\nsay Three.who()\n",
            &["1", "2", "3", "one"],
        ),
        curated(
            Category::Oop,
            "oop_curated_counter",
            "object Counter\n    has total default 0\n    to can bump()\n        set this.total to this.total + 1\n        give back this\n    end\nend\nset bumped to Counter.bump()\nsay bumped.total\nsay Counter.total\n",
            &["1", "0"],
        ),
        curated(
            Category::Oop,
            "oop_curated_nested_object",
            "object NestOuterOne\n    has o default 1\n    object NestInnerOne\n        has i default 2\n    end\n    expect NestInnerOne.i to be 2\nend\nsay NestOuterOne.o\n",
            &["1"],
        ),
        curated(
            Category::Oop,
            "oop_curated_inherited_fields",
            "object Base\n    has base default 3\n    to can show()\n        give back this.base + 1\n    end\nend\nobject Child extends Base\n    has extra default 4\n    to can total()\n        give back this.show() + this.extra\n    end\nend\nsay Child.show()\nsay Child.total()\nsay Base.show()\n",
            &["4", "8", "4"],
        ),
        curated(
            Category::Oop,
            "oop_curated_method_result",
            "object Acc\n    has total default 0\n    to can add(n)\n        set this.total to this.total + n\n        give back this.total\n    end\nend\nsay Acc.add(4)\nsay Acc.add(5)\n",
            &["4", "5"],
        ),
        curated(
            Category::Oop,
            "oop_curated_field_assignment",
            "object Box\n    has value default 1\nend\nsay Box.value\nset Box.value to 9\nsay Box.value\n",
            &["1", "9"],
        ),
        curated(
            Category::Oop,
            "oop_curated_multi_params",
            "object M\n    has x default 7\n    to can add(a, b)\n        give back this.x + a * b\n    end\nend\nsay M.add(2, 3)\n",
            &["13"],
        ),
        curated(
            Category::Oop,
            "oop_curated_two_fields",
            "object Pair\n    has a default 2\n    has b default 5\n    to can sum()\n        give back this.a + this.b\n    end\n    to can diff()\n        give back this.a - this.b\n    end\nend\nsay Pair.a\nsay Pair.b\nsay Pair.sum()\nsay Pair.diff()\n",
            &["2", "5", "7", "-3"],
        ),
        curated_value(
            Category::Oop,
            "oop_curated_unprinted_return_value",
            "object Counter\n    has total default 0\n    to can bump()\n        set this.total to this.total + 1\n        give back this\n    end\nend\nset bumped to Counter.bump()\nsay bumped.total\nbumped.total\n",
            &["1"],
            Typed::Number(1.0),
        ),
    ]
}

fn errors_curated() -> Vec<Case> {
    vec![
        curated_err(
            Category::Errors,
            "err_curated_lexer_unterminated",
            "say \"unterminated\n",
            "LexerError",
            Some("Unterminated string"),
            (1, 5),
        ),
        curated_err(
            Category::Errors,
            "err_curated_lexer_unicode_escape",
            "set s to \"\\u12\"\n",
            "LexerError",
            Some("Unicode escape needs four hex digits, such as \"\\u00e9\""),
            (1, 11),
        ),
        curated_err(
            Category::Errors,
            "err_curated_parser_then",
            "if yes\n    say 1\nend\n",
            "ParserError",
            Some("Expected 'then' but got 'say'"),
            (2, 5),
        ),
        curated_err(
            Category::Errors,
            "err_curated_parser_end",
            "if yes then\n    say 1\n",
            "ParserError",
            Some("Expected 'end' but got Eof"),
            (3, 1),
        ),
        curated_err(
            Category::Errors,
            "err_curated_parser_variable",
            "set 1 to 2\n",
            "ParserError",
            Some("Expected variable name"),
            (1, 5),
        ),
        curated_err(
            Category::Errors,
            "err_curated_analyzer_unknown",
            "say missing_name\n",
            "AnalyzerError",
            Some("Unknown variable 'missing_name'"),
            (1, 5),
        ),
        curated_err(
            Category::Errors,
            "err_curated_analyzer_this",
            "say this\n",
            "AnalyzerError",
            Some("Unknown variable 'this'"),
            (1, 5),
        ),
        curated_err(
            Category::Errors,
            "err_curated_runtime_add",
            "say 1 + \"x\"\n",
            "RuntimeError",
            Some("Cannot add non-numbers"),
            (1, 1),
        ),
        curated_err(
            Category::Errors,
            "err_curated_runtime_div",
            "say 1 / 0\n",
            "RuntimeError",
            Some("Division by zero"),
            (1, 1),
        ),
        curated_err(
            Category::Errors,
            "err_curated_runtime_index",
            "set xs to [1, 2]\nsay xs[9]\n",
            "RuntimeError",
            Some("Index 9 is out of bounds: length is 2, valid indexes are 0 to 1"),
            (2, 1),
        ),
        curated_err(
            Category::Errors,
            "err_curated_runtime_length",
            "say length(nothing)\n",
            "RuntimeError",
            Some("length requires a list or text"),
            (1, 1),
        ),
        curated_err(
            Category::Errors,
            "err_curated_runtime_unknown_function",
            "say no_such_function(1)\n",
            "RuntimeError",
            Some("Unknown function 'no_such_function'"),
            (1, 1),
        ),
        curated_err(
            Category::Errors,
            "err_curated_runtime_break",
            "break\n",
            "RuntimeError",
            Some("'break' is only valid inside a loop"),
            (1, 1),
        ),
        curated_err(
            Category::Errors,
            "err_curated_runtime_constant_assign",
            "constant TAU to 1\nset TAU to 2\n",
            "RuntimeError",
            Some("Cannot assign to constant 'TAU'"),
            (2, 1),
        ),
        curated_err(
            Category::Errors,
            "err_curated_runtime_duplicate_constant",
            "constant TAU to 1\nconstant TAU to 2\n",
            "RuntimeError",
            Some("Constant 'TAU' is already declared"),
            (2, 1),
        ),
        curated_err(
            Category::Errors,
            "err_curated_runtime_duplicate_object",
            "object A\nend\nobject A\nend\n",
            "RuntimeError",
            Some("Object 'A' is already declared"),
            (3, 1),
        ),
        curated_err(
            Category::Errors,
            "err_curated_runtime_missing_module",
            "import NoSuchModuleAnywhere\n",
            "RuntimeError",
            Some("Cannot find module 'NoSuchModuleAnywhere'"),
            (1, 1),
        ),
        curated_err(
            Category::Errors,
            "err_curated_runtime_split_empty_separator",
            "say split(\"abc\", \"\")\n",
            "RuntimeError",
            Some("split has no answer for these arguments"),
            (1, 1),
        ),
        curated_err_with_output(
            Category::Errors,
            "err_curated_runtime_print_then_fail",
            "say \"before\"\nsay 1 / 0\n",
            "RuntimeError",
            Some("Division by zero"),
            &["before"],
            (2, 1),
        ),
        curated(
            Category::Errors,
            "err_curated_caught_error_succeeds",
            "set caught to no\ntry\n    set bad to 1 / 0\ncatch error\n    set caught to yes\n    say \"caught\"\nfinally\n    say \"cleanup\"\nend\nsay caught\n",
            &["caught", "cleanup", "yes"],
        ),
    ]
}

// ---------------------------------------------------------------------------
// Deterministic expansions. Each family iterates a fixed sequence so the same
// source, name and expected outcome are produced on every machine and run.
// ---------------------------------------------------------------------------

fn generated_lexer() -> Vec<Case> {
    let mut out = Vec::new();
    let category = Category::Lexer;

    // Literal spellings in six syntactic positions each.
    let mut literals: Vec<(String, String, &'static str)> = Vec::new();
    for n in -10i64..=20 {
        literals.push((n.to_string(), n.to_string(), "number"));
    }
    for (source, rendered) in [
        ("0.5", "0.5"),
        ("-2.25", "-2.25"),
        ("3.125", "3.125"),
        ("10.5", "10.5"),
    ] {
        literals.push((source.to_string(), rendered.to_string(), "number"));
    }
    for (source, rendered) in [
        ("\"\"", ""),
        ("\"a\"", "a"),
        ("\"text\"", "text"),
        ("\"hello world\"", "hello world"),
        ("\"世界\"", "世界"),
        ("\"🎉\"", "🎉"),
        ("\"caf\\u00e9\"", "café"),
        ("\"e\\u0301\"", "e\u{0301}"),
    ] {
        literals.push((source.to_string(), rendered.to_string(), "text"));
    }
    for (source, rendered) in [("yes", "yes"), ("no", "no"), ("nothing", "nothing")] {
        literals.push((source.to_string(), rendered.to_string(), "other"));
    }
    for (i, (source, rendered, kind)) in literals.iter().enumerate() {
        out.push(ok_case(
            category,
            format!("lex_lit_say_{i}"),
            format!("say {source}\n"),
            vec![rendered.clone()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("lex_lit_assign_{i}"),
            format!("set v to {source}\nsay v\n"),
            vec![rendered.clone()],
            false,
        ));
        let (is_num, is_text) = match *kind {
            "number" => ("yes", "no"),
            "text" => ("no", "yes"),
            _ => ("no", "no"),
        };
        out.push(ok_case(
            category,
            format!("lex_lit_types_{i}"),
            format!(
                "set v to {source}\nsay is_number(v)\nsay is_text(v)\nsay is_list(v)\nsay is_record(v)\n"
            ),
            lines(&[is_num, is_text, "no", "no"]),
            false,
        ));
        out.push(ok_case(
            category,
            format!("lex_lit_singleton_list_{i}"),
            format!("set xs to [{source},]\nsay length(xs)\nsay xs[0]\n"),
            vec!["1".to_string(), rendered.clone()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("lex_lit_equality_{i}"),
            format!("set v to {source}\nsay v == {source}\n"),
            vec!["yes".to_string()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("lex_lit_list_equality_{i}"),
            format!("set xs to [{source}]\nsay xs[0] == {source}\n"),
            vec!["yes".to_string()],
            false,
        ));
    }

    // Arithmetic literal spellings: +, -, *, / and %.
    let values = [0i64, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 12];
    for (i, a) in values.iter().enumerate() {
        for (j, b) in values.iter().enumerate() {
            let idx = i * values.len() + j;
            for (op, result) in [("+", a + b), ("-", a - b), ("*", a * b)] {
                out.push(ok_case(
                    category,
                    format!("lex_arith_{}_{}_{idx}", op_word(op), i),
                    format!("say {a} {op} {b}\n"),
                    vec![result.to_string()],
                    false,
                ));
            }
            if *b > 0 {
                out.push(ok_case(
                    category,
                    format!("lex_mod_{i}_{j}"),
                    format!("say {a} % {b}\n"),
                    vec![(a % b).to_string()],
                    false,
                ));
            }
        }
        for divisor in [1i64, 2, 4, 5, 10] {
            let rendered = if a % divisor == 0 {
                (a / divisor).to_string()
            } else {
                format!("{}", *a as f64 / divisor as f64)
            };
            out.push(ok_case(
                category,
                format!("lex_div_{i}_{divisor}"),
                format!("say {a} / {divisor}\n"),
                vec![rendered],
                false,
            ));
        }
    }

    // String literal escapes, unicode and length.
    let strings: Vec<(&str, usize, Option<&str>)> = vec![
        ("\"\"", 0, Some("")),
        ("\"a\"", 1, Some("a")),
        ("\"abc\"", 3, Some("abc")),
        ("\"a b\"", 3, Some("a b")),
        ("\"世界\"", 2, Some("世界")),
        ("\"🎉\"", 1, Some("🎉")),
        ("\"שלום\"", 4, Some("שלום")),
        ("\"caf\\u00e9\"", 4, Some("café")),
        ("\"e\\u0301\"", 2, Some("e\u{0301}")),
        ("\"a\\nb\"", 3, None),
        ("\"a\\tb\"", 3, None),
        ("\"a\\\"b\"", 3, Some("a\"b")),
        ("\"a\\\\b\"", 3, Some("a\\b")),
        ("\"tab\\there\"", 8, Some("tab\there")),
        ("\"longer text 123\"", 15, Some("longer text 123")),
        ("\"mixed 世界 🎉\"", 10, Some("mixed 世界 🎉")),
    ];
    for (i, (source, chars, rendered)) in strings.iter().enumerate() {
        out.push(ok_case(
            category,
            format!("lex_strlen_{i}"),
            format!("say length({source})\n"),
            vec![chars.to_string()],
            false,
        ));
        if let Some(rendered) = rendered {
            out.push(ok_case(
                category,
                format!("lex_string_{i}"),
                format!("say {source}\n"),
                vec![(*rendered).to_string()],
                false,
            ));
        }
    }

    // Comments before, inside and after statements.
    for n in 0..15i64 {
        out.push(ok_case(
            category,
            format!("lex_comment_leading_{n}"),
            format!("// leading comment {n}\nsay {n}\n// trailing comment\n"),
            vec![n.to_string()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("lex_comment_inline_{n}"),
            format!("say {n} // inline\n\n// gap\nsay {}\n", n + 1),
            vec![n.to_string(), (n + 1).to_string()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("lex_comment_assign_{n}"),
            format!("// only comment on line\nset x to {n}\nsay x\n"),
            vec![n.to_string()],
            false,
        ));
    }

    // Trailing commas in lists and records.
    for n in 0..=20usize {
        let items: Vec<i64> = (1..=n as i64).collect();
        let literal = if items.is_empty() {
            "[]".to_string()
        } else {
            let parts: Vec<String> = items.iter().map(ToString::to_string).collect();
            format!("[{},]", parts.join(", "))
        };
        let mut source = format!("set xs to {literal}\nsay length(xs)\n");
        let mut expected = vec![n.to_string()];
        if n >= 1 {
            source.push_str(&format!("say xs[0]\nsay xs[{n_1}]\n", n_1 = n - 1));
            expected.push("1".to_string());
            expected.push(n.to_string());
        }
        out.push(ok_case(
            category,
            format!("lex_trailing_list_{n}"),
            source,
            expected,
            false,
        ));
    }
    let keys = ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j'];
    for n in 1..=10usize {
        let parts: Vec<String> = (0..n).map(|i| format!("{}: {}", keys[i], i + 1)).collect();
        let record = format!("{{{},}}", parts.join(", "));
        let sum_expr = (0..n)
            .map(|i| format!("r.{}", keys[i]))
            .collect::<Vec<_>>()
            .join(" + ");
        let total: usize = (1..=n).sum();
        out.push(ok_case(
            category,
            format!("lex_trailing_record_{n}"),
            format!("set r to {record}\nsay {sum_expr}\n"),
            vec![total.to_string()],
            false,
        ));
    }
    for depth in 1..=12i64 {
        out.push(ok_case(
            category,
            format!("lex_nested_trailing_lists_{depth}"),
            format!(
                "set xs to [[{depth}, {},], [{}, {},],]\nsay length(xs)\nsay xs[0][1] + xs[1][0]\n",
                depth + 1,
                depth + 2,
                depth + 3
            ),
            vec!["2".to_string(), (2 * depth + 3).to_string()],
            false,
        ));
    }

    // String interpolation.
    for n in 0..=29i64 {
        out.push(ok_case(
            category,
            format!("lex_interp_name_{n}"),
            format!("set name to \"v{n}\"\nsay \"hi {{name}} {{{n}}} {{{n} + 1}}\"\n"),
            vec![format!("hi v{n} {n} {}", n + 1)],
            false,
        ));
        out.push(ok_case(
            category,
            format!("lex_interp_expr_{n}"),
            format!("say \"sum {{{n}}} = {{{n} * 2 + 1}}\"\n"),
            vec![format!("sum {n} = {}", n * 2 + 1)],
            false,
        ));
    }

    // Numeric spellings.
    for (i, (source, rendered)) in [
        ("0.5", "0.5"),
        ("0.25", "0.25"),
        ("0.125", "0.125"),
        ("1.5", "1.5"),
        ("2.5", "2.5"),
        ("-0.5", "-0.5"),
        ("-1.25", "-1.25"),
        ("1e0", "1"),
        ("1e1", "10"),
        ("1e2", "100"),
        ("1e3", "1000"),
        ("1e-1", "0.1"),
        ("1e-2", "0.01"),
        ("1e-3", "0.001"),
        ("2e3", "2000"),
        ("2.5e2", "250"),
    ]
    .iter()
    .enumerate()
    {
        out.push(ok_case(
            category,
            format!("lex_number_say_{i}"),
            format!("say {source}\n"),
            vec![(*rendered).to_string()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("lex_number_equal_{i}"),
            format!("say {source} == {source}\n"),
            vec!["yes".to_string()],
            false,
        ));
    }

    // BOM and CRLF combinations.
    let bodies: [(&[&str], &[&str]); 4] = [
        (&["say \"a\"", "say 1 + 2"], &["a", "3"]),
        (&["set x to 5", "say x * 2"], &["10"]),
        (&["// comment", "say \"ok\""], &["ok"]),
        (
            &["say [1, 2, 3]", "say length([1, 2, 3])"],
            &["[1, 2, 3]", "3"],
        ),
    ];
    for (bi, (body, expected)) in bodies.iter().enumerate() {
        for (ei, eol) in ["\n", "\r\n"].iter().enumerate() {
            for (bom_index, bom) in ["", "\u{FEFF}"].iter().enumerate() {
                let mut source = String::from(*bom);
                for line in body.iter() {
                    source.push_str(line);
                    source.push_str(eol);
                }
                out.push(ok_case(
                    category,
                    format!("lex_eol_bom_{bi}_{ei}_{bom_index}"),
                    source,
                    owned_lines(
                        &expected
                            .iter()
                            .map(|s| (*s).to_string())
                            .collect::<Vec<_>>(),
                    ),
                    false,
                ));
            }
        }
    }

    // Identifier spellings with digits and underscores.
    for i in 0..40i64 {
        let name = format!("value_{i}");
        out.push(ok_case(
            category,
            format!("lex_identifier_{i}"),
            format!("set {name} to {i}\nsay {name} + 1\n"),
            vec![(i + 1).to_string()],
            false,
        ));
    }

    out
}

fn op_word(op: &str) -> &'static str {
    match op {
        "+" => "add",
        "-" => "sub",
        "*" => "mul",
        "/" => "div",
        "%" => "mod",
        "<" => "lt",
        "<=" => "le",
        ">" => "gt",
        ">=" => "ge",
        "==" => "eq",
        "!=" => "ne",
        _ => "op",
    }
}

type CompareOp = (&'static str, fn(i64, i64) -> bool);

fn generated_parser() -> Vec<Case> {
    let mut out = Vec::new();
    let category = Category::Parser;

    // Precedence of + over * and parentheses changing it.
    for a in 0..=6i64 {
        for b in 0..=6i64 {
            for c in 0..=6i64 {
                let idx = (a * 7 + b) * 7 + c;
                out.push(ok_case(
                    category,
                    format!("parse_prec_mul_{idx}"),
                    format!("say {a} + {b} * {c}\n"),
                    vec![(a + b * c).to_string()],
                    false,
                ));
                out.push(ok_case(
                    category,
                    format!("parse_prec_paren_{idx}"),
                    format!("say ({a} + {b}) * {c}\n"),
                    vec![((a + b) * c).to_string()],
                    false,
                ));
            }
        }
    }

    // Left-associativity of subtraction versus parentheses.
    for a in 0..=5i64 {
        for b in 0..=5i64 {
            for c in 0..=5i64 {
                let idx = (a * 6 + b) * 6 + c;
                out.push(ok_case(
                    category,
                    format!("parse_sub_left_{idx}"),
                    format!("say {a} - {b} - {c}\n"),
                    vec![(a - b - c).to_string()],
                    false,
                ));
                out.push(ok_case(
                    category,
                    format!("parse_sub_paren_{idx}"),
                    format!("say {a} - ({b} - {c})\n"),
                    vec![(a - (b - c)).to_string()],
                    false,
                ));
            }
        }
    }

    let compare_values = [0i64, 1, 2, 5, 10];
    let compare_ops: [CompareOp; 6] = [
        ("<", |a, b| a < b),
        ("<=", |a, b| a <= b),
        (">", |a, b| a > b),
        (">=", |a, b| a >= b),
        ("==", |a, b| a == b),
        ("!=", |a, b| a != b),
    ];
    for (i, a) in compare_values.iter().enumerate() {
        for (j, b) in compare_values.iter().enumerate() {
            let idx = i * compare_values.len() + j;
            for (op, check) in compare_ops {
                out.push(ok_case(
                    category,
                    format!("parse_cmp_{}_{idx}", op_word(op)),
                    format!("say {a} {op} {b}\n"),
                    vec![yesno(check(*a, *b))],
                    false,
                ));
            }
        }
    }

    let word_ops: [CompareOp; 6] = [
        ("is", |a, b| a == b),
        ("is not", |a, b| a != b),
        ("is greater than", |a, b| a > b),
        ("is greater than or equal to", |a, b| a >= b),
        ("is less than", |a, b| a < b),
        ("is less than or equal to", |a, b| a <= b),
    ];
    for (i, a) in compare_values.iter().enumerate() {
        for (j, b) in compare_values.iter().enumerate() {
            let idx = i * compare_values.len() + j;
            for (k, (word, check)) in word_ops.iter().enumerate() {
                out.push(ok_case(
                    category,
                    format!("parse_word_cmp_{k}_{idx}"),
                    format!("say {a} {word} {b}\n"),
                    vec![yesno(check(*a, *b))],
                    false,
                ));
            }
        }
    }

    // Unary minus and grouping.
    for n in 0..=25i64 {
        out.push(ok_case(
            category,
            format!("parse_unary_literal_{n}"),
            format!("say -{n}\n"),
            vec![(-n).to_string()],
            false,
        ));
        let offset = n % 5;
        out.push(ok_case(
            category,
            format!("parse_unary_grouped_{n}"),
            format!("set x to {n}\nsay -(x + {offset})\n"),
            vec![(-(n + offset)).to_string()],
            false,
        ));
    }
    for a in 0..=4i64 {
        for b in 0..=4i64 {
            for c in 0..=4i64 {
                let idx = (a * 5 + b) * 5 + c;
                out.push(ok_case(
                    category,
                    format!("parse_grouping_product_{idx}"),
                    format!("say ({a} + {b}) * ({c} + 1)\n"),
                    vec![((a + b) * (c + 1)).to_string()],
                    false,
                ));
            }
        }
    }

    // Nested list indexing.
    let mut matrix_rows = Vec::new();
    for i in 0..4i64 {
        matrix_rows.push(int_list(
            &(0..4i64).map(|j| i * 4 + j + 1).collect::<Vec<_>>(),
        ));
    }
    let matrix = format!("[{}]", matrix_rows.join(", "));
    for i in 0..4i64 {
        for j in 0..4i64 {
            out.push(ok_case(
                category,
                format!("parse_matrix_index_{i}_{j}"),
                format!("set xs to {matrix}\nsay xs[{i}][{j}]\n"),
                vec![(i * 4 + j + 1).to_string()],
                false,
            ));
        }
    }
    let flat: Vec<i64> = (10..20).collect();
    for (index, value) in flat.iter().enumerate() {
        out.push(ok_case(
            category,
            format!("parse_flat_index_{index}"),
            format!("set xs to {}\nsay xs[{index}]\n", int_list(&flat)),
            vec![value.to_string()],
            false,
        ));
    }

    // Record literal and field access in many key orders.
    let keys = ['a', 'b', 'c', 'd', 'e', 'f', 'g', 'h', 'i', 'j'];
    let full_record = format!(
        "{{{}}}",
        (0..10)
            .map(|i| format!("{}: {}", keys[i], i + 1))
            .collect::<Vec<_>>()
            .join(", ")
    );
    for (i, key) in keys.iter().enumerate() {
        out.push(ok_case(
            category,
            format!("parse_record_field_{i}"),
            format!("set r to {full_record}\nsay r.{key}\n"),
            vec![(i + 1).to_string()],
            false,
        ));
    }
    for n in 1..=10usize {
        let sum_expr = (0..n)
            .map(|i| format!("r.{}", keys[i]))
            .collect::<Vec<_>>()
            .join(" + ");
        let total: usize = (1..=n).sum();
        out.push(ok_case(
            category,
            format!("parse_record_sum_{n}"),
            format!("set r to {full_record}\nsay {sum_expr}\n"),
            vec![total.to_string()],
            false,
        ));
    }

    // Boolean words and comparisons combined.
    for (i, a) in [true, false].iter().enumerate() {
        for (j, b) in [true, false].iter().enumerate() {
            let idx = i * 2 + j;
            out.push(ok_case(
                category,
                format!("parse_bool_and_{idx}"),
                format!("say {} and {}\n", yesno(*a), yesno(*b)),
                vec![yesno(*a && *b)],
                false,
            ));
            out.push(ok_case(
                category,
                format!("parse_bool_or_{idx}"),
                format!("say {} or {}\n", yesno(*a), yesno(*b)),
                vec![yesno(*a || *b)],
                false,
            ));
            out.push(ok_case(
                category,
                format!("parse_bool_not_{idx}"),
                format!("say not {}\n", yesno(*a)),
                vec![yesno(!*a)],
                false,
            ));
        }
    }
    for n in 0..=5i64 {
        out.push(ok_case(
            category,
            format!("parse_bool_combo_and_{n}"),
            format!("say {n} < 3 and {n} != 2\n"),
            vec![yesno(n < 3 && n != 2)],
            false,
        ));
        out.push(ok_case(
            category,
            format!("parse_bool_combo_or_{n}"),
            format!("say {n} > 1 or {n} == 0\n"),
            vec![yesno(n > 1 || n == 0)],
            false,
        ));
    }

    // Function definitions, nested calls and multiple parameters.
    for k in 0..=20i64 {
        out.push(ok_case(
            category,
            format!("parse_nested_call_{k}"),
            format!("to f(x)\n    give back x * 2 + 1\nend\nsay f(f({k}))\n"),
            vec![(4 * k + 3).to_string()],
            false,
        ));
    }
    for a in 0..=4i64 {
        for b in 0..=4i64 {
            let idx = a * 5 + b;
            out.push(ok_case(
                category,
                format!("parse_two_arg_call_{idx}"),
                format!("to g(a, b)\n    give back a * 3 + b\nend\nsay g({a}, {b})\n"),
                vec![(3 * a + b).to_string()],
                false,
            ));
        }
    }

    // `when ... matches` constant and destructuring patterns.
    for i in 0..20i64 {
        let a = i % 7;
        let b = (i * 3) % 7;
        out.push(ok_case(
            category,
            format!("parse_when_value_{i}"),
            format!(
                "when {a} matches {b} then\n    say \"match\"\notherwise\n    say \"miss\"\nend\n"
            ),
            vec![if a == b { "match" } else { "miss" }.to_string()],
            false,
        ));
    }
    for i in 0..10i64 {
        let a = i;
        let b = (i * 2) % 11;
        out.push(ok_case(
            category,
            format!("parse_when_list_{i}"),
            format!(
                "when [{a}, {b}] matches [x, y] then\n    say x + y\notherwise\n    say \"no\"\nend\n"
            ),
            vec![(a + b).to_string()],
            false,
        ));
    }

    // Assignments to variables and indexed elements.
    for a in 0..=4i64 {
        for b in 0..=4i64 {
            let idx = a * 5 + b;
            out.push(ok_case(
                category,
                format!("parse_assign_var_{idx}"),
                format!("set x to {a}\nset x to x + {b}\nsay x\n"),
                vec![(a + b).to_string()],
                false,
            ));
            out.push(ok_case(
                category,
                format!("parse_assign_field_{idx}"),
                format!("set r to {{x: {a}}}\nset r.x to {b}\nsay r.x\n"),
                vec![b.to_string()],
                false,
            ));
        }
    }

    out
}

fn generated_control_flow() -> Vec<Case> {
    let mut out = Vec::new();
    let category = Category::ControlFlow;

    // If/else if/else and unless over every pair of small numbers.
    for a in 0..=10i64 {
        for b in 0..=10i64 {
            let idx = a * 11 + b;
            let branch = if a < b {
                "lt"
            } else if a == b {
                "eq"
            } else {
                "gt"
            };
            out.push(ok_case(
                category,
                format!("cf_if_chain_{idx}"),
                format!(
                    "if {a} < {b} then\n    say \"lt\"\nelse if {a} == {b} then\n    say \"eq\"\nelse\n    say \"gt\"\nend\n"
                ),
                vec![branch.to_string()],
                false,
            ));
            out.push(ok_case(
                category,
                format!("cf_unless_{idx}"),
                format!("unless {a} < {b} then\n    say \"notlt\"\nend\n"),
                if a < b {
                    Vec::new()
                } else {
                    vec!["notlt".to_string()]
                },
                false,
            ));
        }
    }

    // Nested conditionals.
    for n in 0..30i64 {
        let expected = if n < 10 {
            if n < 5 {
                "1"
            } else {
                "2"
            }
        } else if n < 20 {
            "3"
        } else {
            "4"
        };
        out.push(ok_case(
            category,
            format!("cf_if_nested_{n}"),
            format!(
                "set n to {n}\nif n < 10 then\n    if n < 5 then\n        say 1\n    else\n        say 2\n    end\nelse\n    if n < 20 then\n        say 3\n    else\n        say 4\n    end\nend\n"
            ),
            vec![expected.to_string()],
            false,
        ));
    }

    // While loops: sum of 1..n, and stepping by 2 or 3.
    for n in 0..=30i64 {
        out.push(ok_case(
            category,
            format!("cf_while_sum_{n}"),
            format!(
                "set i to 0\nset total to 0\nwhile i < {n}\n    set i to i + 1\n    set total to total + i\nend\nsay total\nsay i\n"
            ),
            vec![(n * (n + 1) / 2).to_string(), n.to_string()],
            false,
        ));
    }
    for n in 1..=20i64 {
        for step in [2i64, 3] {
            let mut i = 0i64;
            let mut total = 0i64;
            while i <= n {
                total += i;
                i += step;
            }
            out.push(ok_case(
                category,
                format!("cf_while_step_{n}_{step}"),
                format!(
                    "set i to 0\nset total to 0\nwhile i <= {n}\n    set total to total + i\n    set i to i + {step}\nend\nsay total\n"
                ),
                vec![total.to_string()],
                false,
            ));
        }
    }

    // Counted repeats and repeat-until.
    for n in 0..=30i64 {
        out.push(ok_case(
            category,
            format!("cf_repeat_count_{n}"),
            format!(
                "set total to 0\nrepeat {n} times\n    set total to total + 1\nend\nsay total\n"
            ),
            vec![n.to_string()],
            false,
        ));
    }
    for target in 1..=25i64 {
        out.push(ok_case(
            category,
            format!("cf_repeat_until_{target}"),
            format!("set i to 0\nrepeat\n    set i to i + 1\nuntil i == {target}\nsay i\n"),
            vec![target.to_string()],
            false,
        ));
    }

    // Ranges with `by`: start, end and step combinations.
    for start in 0..=4i64 {
        for delta in 0..=5i64 {
            let end = start + delta;
            for step in 1..=3i64 {
                let mut sum = 0i64;
                let mut i = start;
                while i <= end {
                    sum += i;
                    i += step;
                }
                out.push(ok_case(
                    category,
                    format!("cf_range_sum_{start}_{delta}_{step}"),
                    format!(
                        "set total to 0\nfor each i from {start} to {end} by {step}\n    set total to total + i\nend\nsay total\n"
                    ),
                    vec![sum.to_string()],
                    false,
                ));
            }
        }
    }

    // For-each over generated lists.
    for list_idx in 0..30i64 {
        let len = (list_idx % 11) as usize;
        let values: Vec<i64> = (0..len).map(|j| (j as i64 * 3 + list_idx) % 7).collect();
        let sum: i64 = values.iter().sum();
        out.push(ok_case(
            category,
            format!("cf_for_each_list_{list_idx}"),
            format!(
                "set total to 0\nfor each x in {}\n    set total to total + x\nend\nsay total\n",
                int_list(&values)
            ),
            vec![sum.to_string()],
            false,
        ));
    }

    // Skip and break together over generated ranges.
    for n in 2..=15i64 {
        for skip_mod in [2i64, 3, 5] {
            let break_at = n / 2 + 1;
            let mut emitted = Vec::new();
            for i in 0..=n {
                if i % skip_mod == 0 {
                    continue;
                }
                if i == break_at {
                    break;
                }
                emitted.push(i.to_string());
            }
            out.push(ok_case(
                category,
                format!("cf_skip_break_{n}_{skip_mod}"),
                format!(
                    "for each i from 0 to {n}\n    if i % {skip_mod} == 0 then\n        skip\n    end\n    if i == {break_at} then\n        break\n    end\n    say i\nend\n"
                ),
                emitted,
                false,
            ));
        }
    }

    // While-true with break.
    for n in 1..=20i64 {
        out.push(ok_case(
            category,
            format!("cf_while_break_{n}"),
            format!(
                "set i to 0\nwhile yes\n    set i to i + 1\n    if i == {n} then\n        break\n    end\nend\nsay i\n"
            ),
            vec![n.to_string()],
            false,
        ));
    }

    // Function definitions with arithmetic bodies.
    for n in 0..50i64 {
        let k = 2 + n % 4;
        let c = n % 5;
        let x = n % 9;
        let y = (n * 2) % 7;
        out.push(ok_case(
            category,
            format!("cf_function_body_{n}"),
            format!("to f(x, y)\n    give back x * {k} + y + {c}\nend\nsay f({x}, {y})\n"),
            vec![(x * k + y + c).to_string()],
            false,
        ));
    }

    // Recursion: Fibonacci and factorial.
    for n in 0..=12i64 {
        let mut fib = [0i64; 13];
        fib[1] = 1;
        for i in 2..=12 {
            fib[i] = fib[i - 1] + fib[i - 2];
        }
        out.push(ok_case(
            category,
            format!("cf_fib_{n}"),
            format!(
                "to fib(n)\n    if n < 2 then\n        give back n\n    end\n    give back fib(n - 1) + fib(n - 2)\nend\nsay fib({n})\n"
            ),
            vec![fib[n as usize].to_string()],
            false,
        ));
    }
    for n in 0..=10i64 {
        let fact: i64 = (1..=n).product();
        out.push(ok_case(
            category,
            format!("cf_fact_{n}"),
            format!(
                "to fact(n)\n    if n <= 1 then\n        give back 1\n    else\n        give back n * fact(n - 1)\n    end\nend\nsay fact({n})\n"
            ),
            vec![fact.to_string()],
            false,
        ));
    }

    // Try/catch/finally: caught failure and successful try.
    for i in 1..=20i64 {
        out.push(ok_case(
            category,
            format!("cf_try_caught_{i}"),
            format!(
                "set caught to no\ntry\n    set bad to {i} / 0\ncatch error\n    set caught to yes\nfinally\n    say \"done\"\nend\nsay caught\n"
            ),
            vec!["done".to_string(), "yes".to_string()],
            false,
        ));
    }
    for i in 0..20i64 {
        out.push(ok_case(
            category,
            format!("cf_try_clean_{i}"),
            format!(
                "set caught to no\ntry\n    say {i}\ncatch error\n    set caught to yes\nfinally\n    say \"clean\"\nend\nsay caught\n"
            ),
            vec![i.to_string(), "clean".to_string(), "no".to_string()],
            false,
        ));
    }

    // `when` matching on values and destructured lists.
    for i in 0..20i64 {
        let a = i % 5;
        let b = (i * 2) % 5;
        out.push(ok_case(
            category,
            format!("cf_when_value_{i}"),
            format!(
                "when {a} matches {b} then\n    say \"match\"\notherwise\n    say \"miss\"\nend\n"
            ),
            vec![if a == b { "match" } else { "miss" }.to_string()],
            false,
        ));
    }
    for i in 0..20i64 {
        let a = i % 4;
        let b = i % 7;
        out.push(ok_case(
            category,
            format!("cf_when_list_{i}"),
            format!(
                "when [{a}, {b}] matches [x, y] then\n    say x + y\notherwise\n    say \"no\"\nend\n"
            ),
            vec![(a + b).to_string()],
            false,
        ));
    }
    for i in 0..10i64 {
        out.push(ok_case(
            category,
            format!("cf_when_length_mismatch_{i}"),
            format!(
                "when [1, 2, {i}] matches [x, y] then\n    say x + y\notherwise\n    say \"no\"\nend\n"
            ),
            vec!["no".to_string()],
            false,
        ));
    }

    // Nested repeats and loops.
    for a in 1..=5i64 {
        for b in 1..=5i64 {
            out.push(ok_case(
                category,
                format!("cf_nested_repeat_{a}_{b}"),
                format!(
                    "set total to 0\nrepeat {a} times\n    repeat {b} times\n        set total to total + 1\n    end\nend\nsay total\n"
                ),
                vec![(a * b).to_string()],
                false,
            ));
        }
    }
    for a in 1..=6i64 {
        for b in 1..=6i64 {
            out.push(ok_case(
                category,
                format!("cf_nested_for_{a}_{b}"),
                format!(
                    "set total to 0\nfor each i from 1 to {a}\n    for each j from 1 to {b}\n        set total to total + i * j\n    end\nend\nsay total\n"
                ),
                vec![((a * (a + 1) / 2) * (b * (b + 1) / 2)).to_string()],
                false,
            ));
        }
    }

    // A function containing a while loop.
    for n in 0..=30i64 {
        out.push(ok_case(
            category,
            format!("cf_function_loop_{n}"),
            format!(
                "to sum_to(n)\n    set total to 0\n    set i to 0\n    while i < n\n        set i to i + 1\n        set total to total + i\n    end\n    give back total\nend\nsay sum_to({n})\n"
            ),
            vec![(n * (n + 1) / 2).to_string()],
            false,
        ));
    }

    // Branch selection across thresholds.
    for n in 0..=20i64 {
        out.push(ok_case(
            category,
            format!("cf_threshold_low_high_{n}"),
            format!("set n to {n}\nif n < 7 then\n    say \"low\"\nelse\n    say \"high\"\nend\n"),
            vec![if n < 7 { "low" } else { "high" }.to_string()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("cf_threshold_even_{n}"),
            format!(
                "set n to {n}\nif n % 2 == 0 then\n    say \"even\"\nelse\n    say \"odd\"\nend\n"
            ),
            vec![if n % 2 == 0 { "even" } else { "odd" }.to_string()],
            false,
        ));
        let band = if n > 15 {
            "big"
        } else if n > 8 {
            "mid"
        } else {
            "small"
        };
        out.push(ok_case(
            category,
            format!("cf_threshold_band_{n}"),
            format!(
                "set n to {n}\nif n > 15 then\n    say \"big\"\nelse if n > 8 then\n    say \"mid\"\nelse\n    say \"small\"\nend\n"
            ),
            vec![band.to_string()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("cf_threshold_not_{n}"),
            format!(
                "set n to {n}\nif not (n == 13) then\n    say \"safe\"\nelse\n    say \"unlucky\"\nend\n"
            ),
            vec![if n == 13 { "unlucky" } else { "safe" }.to_string()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("cf_threshold_unless_{n}"),
            format!("set n to {n}\nunless n == 5 then\n    say \"notfive\"\nend\n"),
            if n == 5 {
                Vec::new()
            } else {
                vec!["notfive".to_string()]
            },
            false,
        ));
    }

    // While loops counting iterations at different step sizes.
    for n in 1..=30i64 {
        for step in 1..=3i64 {
            let mut i = 0i64;
            let mut count = 0i64;
            while i < n {
                i += step;
                count += 1;
            }
            out.push(ok_case(
                category,
                format!("cf_while_count_{n}_{step}"),
                format!(
                    "set i to 0\nset count to 0\nwhile i < {n}\n    set i to i + {step}\n    set count to count + 1\nend\nsay count\nsay i\n"
                ),
                vec![count.to_string(), i.to_string()],
                false,
            ));
        }
    }

    // For-each with skip filters.
    for list_idx in 0..30i64 {
        let len = (list_idx % 10 + 1) as usize;
        let values: Vec<i64> = (0..len).map(|j| (j as i64 * 2 + list_idx) % 13).collect();
        for filter in [2i64, 3, 5] {
            let sum: i64 = values.iter().filter(|v| **v % filter != 0).sum();
            out.push(ok_case(
                category,
                format!("cf_for_each_filter_{list_idx}_{filter}"),
                format!(
                    "set total to 0\nfor each x in {}\n    if x % {filter} == 0 then\n        skip\n    end\n    set total to total + x\nend\nsay total\n",
                    int_list(&values)
                ),
                vec![sum.to_string()],
                false,
            ));
        }
    }

    // Two functions where one calls the other.
    for a in 0..=9i64 {
        for b in 0..=9i64 {
            let idx = a * 10 + b;
            out.push(ok_case(
                category,
                format!("cf_functions_call_{idx}"),
                format!(
                    "to double(x)\n    give back x * 2\nend\nto combine(x, y)\n    give back double(x) + y\nend\nsay combine({a}, {b})\n"
                ),
                vec![(2 * a + b).to_string()],
                false,
            ));
        }
    }

    // Three-parameter function.
    for a in 0..=4i64 {
        for b in 0..=4i64 {
            for c in 0..=4i64 {
                let idx = (a * 5 + b) * 5 + c;
                out.push(ok_case(
                    category,
                    format!("cf_functions_three_{idx}"),
                    format!(
                        "to h(a, b, c)\n    give back a * 100 + b * 10 + c\nend\nsay h({a}, {b}, {c})\n"
                    ),
                    vec![(a * 100 + b * 10 + c).to_string()],
                    false,
                ));
            }
        }
    }

    // Summing with repeat-until.
    for target in 1..=30i64 {
        out.push(ok_case(
            category,
            format!("cf_repeat_until_sum_{target}"),
            format!(
                "set total to 0\nset i to 0\nrepeat\n    set i to i + 1\n    set total to total + i\nuntil i == {target}\nsay total\n"
            ),
            vec![(target * (target + 1) / 2).to_string()],
            false,
        ));
    }

    // Range loops that print every visited value.
    for start in 0..=5i64 {
        for end in start..=5i64 {
            for step in 1..=2i64 {
                let mut items = Vec::new();
                let mut i = start;
                while i <= end {
                    items.push(i.to_string());
                    i += step;
                }
                out.push(ok_case(
                    category,
                    format!("cf_range_values_{start}_{end}_{step}"),
                    format!("for each i from {start} to {end} by {step}\n    say i\nend\n"),
                    items,
                    false,
                ));
            }
        }
    }

    // Break out of an inner loop.
    for i in 1..=5i64 {
        for j in 1..=5i64 {
            let mut total = 0i64;
            for a in 1..=i {
                for b in 1..=j {
                    if b > 2 {
                        break;
                    }
                    total += a * b;
                }
            }
            out.push(ok_case(
                category,
                format!("cf_break_inner_{i}_{j}"),
                format!(
                    "set total to 0\nfor each a from 1 to {i}\n    for each b from 1 to {j}\n        if b > 2 then\n            break\n        end\n        set total to total + a * b\n    end\nend\nsay total\n"
                ),
                vec![total.to_string()],
                false,
            ));
        }
    }

    // Finally runs even when no failure occurred.
    for n in 0..30i64 {
        out.push(ok_case(
            category,
            format!("cf_try_finally_no_error_{n}"),
            format!(
                "set result to 0\ntry\n    set result to {n} + 1\n    say result\ncatch error\n    say \"never\"\nfinally\n    set result to result * 2\nend\nsay result\n"
            ),
            vec![(n + 1).to_string(), (2 * (n + 1)).to_string()],
            false,
        ));
    }

    // Early returns inside a function.
    for n in 0..=30i64 {
        let expected = if n % 2 == 0 { n / 2 } else { n * 2 };
        out.push(ok_case(
            category,
            format!("cf_early_return_{n}"),
            format!(
                "to pick(n)\n    if n % 2 == 0 then\n        give back n / 2\n    end\n    give back n * 2\nend\nsay pick({n})\n"
            ),
            vec![expected.to_string()],
            false,
        ));
    }

    out
}

fn generated_stdlib() -> Vec<Case> {
    let mut out = Vec::new();
    let category = Category::Stdlib;

    let base_texts = [
        "",
        "a",
        "abc",
        "AbCd",
        "  padded  ",
        "hello world",
        "redblue",
        "Café",
        "世界",
        "🎉",
        "a b c",
        "x-y-z",
    ];
    for (i, text) in base_texts.iter().enumerate() {
        let literal = escape_redblue_text(text);
        out.push(ok_case(
            category,
            format!("std_text_upper_base_{i}"),
            format!("say uppercase(\"{literal}\")\n"),
            vec![text.to_uppercase()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("std_text_lower_base_{i}"),
            format!("say lowercase(\"{literal}\")\n"),
            vec![text.to_lowercase()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("std_text_trim_base_{i}"),
            format!("say trim(\"{literal}\")\n"),
            vec![text.trim().to_string()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("std_text_len_base_{i}"),
            format!("say length(\"{literal}\")\n"),
            vec![text.chars().count().to_string()],
            false,
        ));
    }

    // Deterministic text token combinations.
    let pieces = ["a", "B", "c", " ", "-", "é", "世", "1"];
    for i in 0..100usize {
        let len = i % 6 + 1;
        let mut text = String::new();
        for j in 0..len {
            text.push_str(pieces[(i * 3 + j * 5) % pieces.len()]);
        }
        let literal = escape_redblue_text(&text);
        out.push(ok_case(
            category,
            format!("std_text_upper_tok_{i}"),
            format!("say uppercase(\"{literal}\")\n"),
            vec![text.to_uppercase()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("std_text_lower_tok_{i}"),
            format!("say lowercase(\"{literal}\")\n"),
            vec![text.to_lowercase()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("std_text_trim_tok_{i}"),
            format!("say trim(\"{literal}\")\n"),
            vec![text.trim().to_string()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("std_text_len_tok_{i}"),
            format!("say length(\"{literal}\")\n"),
            vec![text.chars().count().to_string()],
            false,
        ));
    }

    // Contains / starts_with / ends_with across haystack and needle matrices.
    let haystacks = [
        "hello world",
        "abcabc",
        "redblue",
        "",
        "世界你好",
        "a b c",
        "Hello",
        "banana",
        "mississippi",
        "xyz",
        "a,b,c",
        "  spaced  ",
    ];
    let needles = [
        "a", "b", "l", "o", "z", "he", "lo", "wor", "ell", "世界", "xyz", "banana",
    ];
    for (hi, haystack) in haystacks.iter().enumerate() {
        let hay_literal = escape_redblue_text(haystack);
        for (ni, needle) in needles.iter().enumerate() {
            let needle_literal = escape_redblue_text(needle);
            out.push(ok_case(
                category,
                format!("std_text_contains_{hi}_{ni}"),
                format!("say contains(\"{hay_literal}\", \"{needle_literal}\")\n"),
                vec![yesno(haystack.contains(needle))],
                false,
            ));
            out.push(ok_case(
                category,
                format!("std_text_starts_{hi}_{ni}"),
                format!("say starts_with(\"{hay_literal}\", \"{needle_literal}\")\n"),
                vec![yesno(haystack.starts_with(needle))],
                false,
            ));
            out.push(ok_case(
                category,
                format!("std_text_ends_{hi}_{ni}"),
                format!("say ends_with(\"{hay_literal}\", \"{needle_literal}\")\n"),
                vec![yesno(haystack.ends_with(needle))],
                false,
            ));
        }
    }

    // Replacement across texts, needles and replacements.
    let replace_from = ["a", "b", "l", "b", " "];
    let replace_to = ["X", "-", "ZZ", "ab"];
    for i in 0..40usize {
        let text = base_texts[i % base_texts.len()];
        let from = replace_from[i % replace_from.len()];
        let to = replace_to[(i / 4) % replace_to.len()];
        let text_literal = escape_redblue_text(text);
        let from_literal = escape_redblue_text(from);
        let to_literal = escape_redblue_text(to);
        out.push(ok_case(
            category,
            format!("std_text_replace_{i}"),
            format!("say replace(\"{text_literal}\", \"{from_literal}\", \"{to_literal}\")\n"),
            vec![text.replace(from, to)],
            false,
        ));
    }

    // Split and join on generated token lists.
    let delimiters = [",", "|", "-"];
    for i in 0..20usize {
        let len = i % 5 + 1;
        let delim = delimiters[i % delimiters.len()];
        let delim_literal = escape_redblue_text(delim);
        let tokens: Vec<String> = (0..len).map(|k| format!("t{}", (i + k) % 4)).collect();
        let text = tokens.join(delim);
        let text_literal = escape_redblue_text(&text);
        out.push(ok_case(
            category,
            format!("std_split_join_normal_{i}"),
            format!(
                "set parts to split(\"{text_literal}\", \"{delim_literal}\")\nsay length(parts)\nsay join(parts, \"::\")\n"
            ),
            vec![len.to_string(), tokens.join("::")],
            false,
        ));
    }
    for i in 0..20usize {
        let len = i % 3 + 1;
        let delim = delimiters[i % delimiters.len()];
        let delim_literal = escape_redblue_text(delim);
        let tokens: Vec<String> = (0..len).map(|k| format!("e{}", (i + k) % 3)).collect();
        let text = format!("{delim}{}{delim}", tokens.join(delim));
        let text_literal = escape_redblue_text(&text);
        let split_parts: Vec<&str> = text.split(delim).collect();
        out.push(ok_case(
            category,
            format!("std_split_join_edge_{i}"),
            format!(
                "set parts to split(\"{text_literal}\", \"{delim_literal}\")\nsay length(parts)\nsay join(parts, \"::\")\n"
            ),
            vec![
                split_parts.len().to_string(),
                split_parts.join("::"),
            ],
            false,
        ));
    }

    // Math builtins over exact integer and half/fractional boundaries.
    for n in 0..=50i64 {
        out.push(ok_case(
            category,
            format!("std_math_abs_neg_{n}"),
            format!("say abs(0 - {n})\n"),
            vec![n.to_string()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("std_math_abs_{n}"),
            format!("say abs({n})\n"),
            vec![n.to_string()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("std_math_floor_{n}"),
            format!("say floor({n} + 0.5)\n"),
            vec![n.to_string()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("std_math_ceil_{n}"),
            format!("say ceil({n} + 0.25)\n"),
            vec![(n + 1).to_string()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("std_math_round_{n}"),
            format!("say round({n} + 0.25)\n"),
            vec![n.to_string()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("std_math_sqrt_{n}"),
            format!("say sqrt({})\n", n * n),
            vec![n.to_string()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("std_math_pow_square_{n}"),
            format!("say pow({n}, 2)\n"),
            vec![(n * n).to_string()],
            false,
        ));
        let exponent = n % 11;
        out.push(ok_case(
            category,
            format!("std_math_pow_two_{n}"),
            format!("say pow(2, {exponent})\n"),
            vec![(1i64 << exponent).to_string()],
            false,
        ));
    }
    for base in 1..=9i64 {
        for exponent in 0..=4u32 {
            out.push(ok_case(
                category,
                format!("std_math_pow_matrix_{base}_{exponent}"),
                format!("say pow({base}, {exponent})\n"),
                vec![base.pow(exponent).to_string()],
                false,
            ));
        }
    }

    // Type predicates over every literal kind.
    let typed_values: Vec<(&str, &str)> = vec![
        ("0", "number"),
        ("1", "number"),
        ("-2", "number"),
        ("3.5", "number"),
        ("\"\"", "text"),
        ("\"x\"", "text"),
        ("\"世界\"", "text"),
        ("[]", "list"),
        ("[1, 2]", "list"),
        ("[\"a\"]", "list"),
        ("{a: 1}", "record"),
        ("{a: 1, b: 2}", "record"),
        ("yes", "other"),
        ("no", "other"),
        ("nothing", "other"),
    ];
    for (i, (source, kind)) in typed_values.iter().enumerate() {
        let expected = match *kind {
            "number" => ["yes", "no", "no", "no"],
            "text" => ["no", "yes", "no", "no"],
            "list" => ["no", "no", "yes", "no"],
            "record" => ["no", "no", "no", "yes"],
            _ => ["no", "no", "no", "no"],
        };
        out.push(ok_case(
            category,
            format!("std_type_predicate_{i}"),
            format!(
                "set v to {source}\nsay is_number(v)\nsay is_text(v)\nsay is_list(v)\nsay is_record(v)\n"
            ),
            lines(&expected),
            false,
        ));
    }

    // List builtins over deterministic lists.
    for i in 0..60i64 {
        let len = (i % 9) as usize;
        let values: Vec<i64> = (0..len).map(|j| (i * 5 + j as i64 * 3) % 11).collect();
        let mut sorted = values.clone();
        sorted.sort_unstable();
        let mut reversed = values.clone();
        reversed.reverse();
        let mut pushed = values.clone();
        pushed.push(7);
        out.push(ok_case(
            category,
            format!("std_list_ops_{i}"),
            format!(
                "set xs to {}\nsay length(xs)\nsay reverse(xs)\nsay sort(xs)\nsay push(xs, 7)\nsay length(push(xs, 7))\n",
                int_list(&values)
            ),
            vec![
                values.len().to_string(),
                int_list(&reversed),
                int_list(&sorted),
                int_list(&pushed),
                pushed.len().to_string(),
            ],
            false,
        ));
    }
    for i in 0..50i64 {
        let len = (i % 8 + 1) as usize;
        let values: Vec<i64> = (0..len).map(|j| (i * 7 + j as i64 * 2) % 13).collect();
        let mut source = format!("set xs to {}\n", int_list(&values));
        let mut expected = Vec::new();
        for (index, value) in values.iter().enumerate() {
            source.push_str(&format!("say xs[{index}]\n"));
            expected.push(value.to_string());
        }
        out.push(ok_case(
            category,
            format!("std_list_index_{i}"),
            source,
            expected,
            false,
        ));
    }

    // JSON parse/stringify round trips on generated documents.
    for i in 0..50i64 {
        let json = format!("{{\"a\": {i}, \"b\": [{i}, {}], \"c\": \"v{i}\"}}", i + 1);
        let literal = escape_redblue_text(&json);
        out.push(ok_case(
            category,
            format!("std_json_flat_{i}"),
            format!(
                "import json\nset r to json.parse(\"{literal}\")\nsay r.a\nsay r.b[1]\nsay r.c\nset roundtrip to json.parse(json.stringify(r))\nsay roundtrip.a\nsay roundtrip.b[0]\nsay roundtrip.c\n"
            ),
            vec![
                i.to_string(),
                (i + 1).to_string(),
                format!("v{i}"),
                i.to_string(),
                i.to_string(),
                format!("v{i}"),
            ],
            false,
        ));
    }
    for i in 0..20i64 {
        let json = format!("{{\"outer\": {{\"inner\": [{i}, {}, {}]}}}}", i * 2, i * 3);
        let literal = escape_redblue_text(&json);
        out.push(ok_case(
            category,
            format!("std_json_nested_{i}"),
            format!(
                "import json\nset r to json.parse(\"{literal}\")\nsay r.outer.inner[1]\nset roundtrip to json.parse(json.stringify(r))\nsay roundtrip.outer.inner[2]\n"
            ),
            vec![(i * 2).to_string(), (i * 3).to_string()],
            false,
        ));
    }

    // CSV parse/stringify round trips on generated grids.
    for g in 0..50usize {
        let rows = g / 4 % 3 + 2;
        let cols = g % 4 + 1;
        let grid: Vec<Vec<String>> = (0..rows)
            .map(|r| (0..cols).map(|c| format!("r{}c{}g{}", r, c, g)).collect())
            .collect();
        let csv_text = grid
            .iter()
            .map(|row| row.join(","))
            .collect::<Vec<_>>()
            .join("\n");
        let literal = escape_redblue_text(&csv_text);
        let top_left = &grid[0][0];
        let bottom_right = &grid[rows - 1][cols - 1];
        out.push(ok_case(
            category,
            format!("std_csv_grid_{g}"),
            format!(
                "import csv\nset rows to csv.parse(\"{literal}\")\nsay rows[0][0]\nsay rows[{}][{}]\nset roundtrip to csv.parse(csv.stringify(rows))\nsay roundtrip[0][0]\nsay roundtrip[{}][{}]\n",
                rows - 1,
                cols - 1,
                rows - 1,
                cols - 1
            ),
            vec![
                top_left.clone(),
                bottom_right.clone(),
                top_left.clone(),
                bottom_right.clone(),
            ],
            false,
        ));
    }

    // Bytes conversion and byte length.
    let byte_texts = [
        "",
        "a",
        "abc",
        "hé",
        "世界",
        "🎉",
        "redblue",
        "mixed 世界",
        "space here",
        "12345",
    ];
    for (i, text) in byte_texts.iter().enumerate() {
        let literal = escape_redblue_text(text);
        out.push(ok_case(
            category,
            format!("std_bytes_roundtrip_{i}"),
            format!("set b to bytes.from_text(\"{literal}\")\nsay length(b)\nsay bytes.text(b)\n"),
            vec![text.len().to_string(), (*text).to_string()],
            false,
        ));
    }

    // Hex encoding and decoding round trip.
    for (i, text) in [
        "a",
        "ab",
        "abc",
        "hi",
        "redblue",
        "hé",
        "世界",
        "🎉",
        "x-y-z",
        "hello world",
    ]
    .iter()
    .enumerate()
    {
        let encoded = hex_encode(text);
        let bytes_list = byte_list(text.as_bytes());
        let literal = escape_redblue_text(text);
        out.push(ok_case(
            category,
            format!("std_hex_roundtrip_{i}"),
            format!("import hex\nsay hex.encode(\"{literal}\")\nsay hex.decode(\"{encoded}\")\n"),
            vec![encoded, bytes_list],
            false,
        ));
    }

    out
}

fn hex_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.as_bytes() {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn byte_list(bytes: &[u8]) -> String {
    let rendered: Vec<String> = bytes.iter().map(ToString::to_string).collect();
    format!("[{}]", rendered.join(", "))
}

fn generated_oop() -> Vec<Case> {
    let mut out = Vec::new();
    let category = Category::Oop;

    // Object field plus method arithmetic, in two shapes.
    for a in 0..=12i64 {
        for b in 0..=12i64 {
            let idx = a * 13 + b;
            let k = (a + b) % 7;
            out.push(ok_case(
                category,
                format!("oop_field_method_{idx}"),
                format!(
                    "object Obj\n    has base default {a}\n    to can combine(x)\n        give back this.base + x * {b}\n    end\nend\nsay Obj.base\nsay Obj.combine({k})\n"
                ),
                vec![a.to_string(), (a + k * b).to_string()],
                false,
            ));
            out.push(ok_case(
                category,
                format!("oop_field_get_{idx}"),
                format!(
                    "object Obj\n    has base default {a}\n    to can get()\n        give back this.base * {b} + 1\n    end\nend\nsay Obj.get()\n"
                ),
                vec![(a * b + 1).to_string()],
                false,
            ));
        }
    }

    // Two fields and two methods.
    for a in 0..=12i64 {
        for b in 0..=12i64 {
            let idx = a * 13 + b;
            out.push(ok_case(
                category,
                format!("oop_multi_field_{idx}"),
                format!(
                    "object Pair\n    has a default {a}\n    has b default {b}\n    to can sum()\n        give back this.a + this.b\n    end\n    to can diff()\n        give back this.a - this.b\n    end\nend\nsay Pair.a\nsay Pair.b\nsay Pair.sum()\nsay Pair.diff()\n"
                ),
                vec![
                    a.to_string(),
                    b.to_string(),
                    (a + b).to_string(),
                    (a - b).to_string(),
                ],
                false,
            ));
        }
    }
    for a in 0..=8i64 {
        for b in 0..=8i64 {
            let idx = a * 9 + b;
            out.push(ok_case(
                category,
                format!("oop_two_methods_{idx}"),
                format!(
                    "object Calc\n    has base default {a}\n    has factor default {b}\n    to can add(x)\n        give back this.base + x * this.factor\n    end\n    to can sub(x)\n        give back this.base - x * this.factor\n    end\nend\nsay Calc.add(2)\nsay Calc.sub(1)\nsay Calc.add(0)\n"
                ),
                vec![
                    (a + 2 * b).to_string(),
                    (a - b).to_string(),
                    a.to_string(),
                ],
                false,
            ));
        }
    }

    // Inheritance: override, three-level chain, inherited fields.
    for n in 0..=20i64 {
        out.push(ok_case(
            category,
            format!("oop_inherit_override_{n}"),
            format!(
                "object Parent\n    has base default {n}\n    to can value()\n        give back this.base + 1\n    end\nend\nobject Child extends Parent\n    to can value()\n        give back this.base + 2\n    end\nend\nsay Parent.value()\nsay Child.value()\n"
            ),
            vec![(n + 1).to_string(), (n + 2).to_string()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("oop_inherit_three_{n}"),
            format!(
                "object Grand\n    has base default {n}\n    to can level()\n        give back \"grand\"\n    end\nend\nobject Mid extends Grand\n    to can level()\n        give back \"mid\"\n    end\nend\nobject Leaf extends Mid\n    has extra default {n}\n    to can value()\n        give back this.base + this.extra\n    end\nend\nsay Grand.level()\nsay Mid.level()\nsay Leaf.level()\nsay Leaf.value()\n"
            ),
            vec![
                "grand".to_string(),
                "mid".to_string(),
                "mid".to_string(),
                (2 * n).to_string(),
            ],
            false,
        ));
    }
    for a in 0..=10i64 {
        for b in 0..=10i64 {
            let idx = a * 11 + b;
            out.push(ok_case(
                category,
                format!("oop_inherit_fields_{idx}"),
                format!(
                    "object Base\n    has base default {a}\n    to can show()\n        give back this.base + 1\n    end\nend\nobject Child extends Base\n    has extra default {b}\n    to can total()\n        give back this.show() + this.extra\n    end\nend\nsay Child.show()\nsay Child.total()\nsay Base.show()\n"
                ),
                vec![
                    (a + 1).to_string(),
                    (a + b + 1).to_string(),
                    (a + 1).to_string(),
                ],
                false,
            ));
        }
    }

    // Mutating `this` fields inside methods.
    for n in 0..=30i64 {
        let first = n % 5 + 1;
        let second = n % 7 + 2;
        out.push(ok_case(
            category,
            format!("oop_this_mutation_{n}"),
            format!(
                "object Counter\n    has total default 0\n    to can add(x, y)\n        set this.total to this.total + x\n        set this.total to this.total + y\n        give back this.total\n    end\nend\nsay Counter.add({first}, {second})\n"
            ),
            vec![(first + second).to_string()],
            false,
        ));
        out.push(ok_case(
            category,
            format!("oop_this_return_{n}"),
            format!(
                "object Box\n    has total default 0\n    to can bump(n)\n        set this.total to this.total + n\n        give back this\n    end\nend\nset b to Box.bump({n})\nsay b.total\n"
            ),
            vec![n.to_string()],
            false,
        ));
    }

    // Loops inside methods.
    for n in 0..=30i64 {
        out.push(ok_case(
            category,
            format!("oop_method_while_{n}"),
            format!(
                "object Sum\n    to can to_n(n)\n        set total to 0\n        set i to 0\n        while i < n\n            set i to i + 1\n            set total to total + i\n        end\n        give back total\n    end\nend\nsay Sum.to_n({n})\n"
            ),
            vec![(n * (n + 1) / 2).to_string()],
            false,
        ));
    }
    for n in 1..=20i64 {
        out.push(ok_case(
            category,
            format!("oop_method_for_{n}"),
            format!(
                "object SumFor\n    to can to_n(n)\n        set total to 0\n        for each i from 1 to n\n            set total to total + i\n        end\n        give back total\n    end\nend\nsay SumFor.to_n({n})\n"
            ),
            vec![(n * (n + 1) / 2).to_string()],
            false,
        ));
    }

    // Methods with multiple parameters and field arithmetic.
    for a in 0..=12i64 {
        for b in 0..=12i64 {
            let idx = a * 13 + b;
            out.push(ok_case(
                category,
                format!("oop_method_params_{idx}"),
                format!(
                    "object M\n    has base default {a}\n    to can op(x, y)\n        give back this.base + x * y - {b}\n    end\nend\nsay M.op(2, 3)\nsay M.op({a}, {b})\n"
                ),
                vec![
                    (a + 6 - b).to_string(),
                    (a + a * b - b).to_string(),
                ],
                false,
            ));
        }
    }

    // Reassigning an object's default field.
    for n in 0..=20i64 {
        let replacement = n * 2 + 1;
        out.push(ok_case(
            category,
            format!("oop_field_reassign_{n}"),
            format!(
                "object Box\n    has value default {n}\nend\nsay Box.value\nset Box.value to {replacement}\nsay Box.value\n"
            ),
            vec![n.to_string(), replacement.to_string()],
            false,
        ));
    }

    // Two independent objects in one program.
    for a in 0..=10i64 {
        for b in 0..=10i64 {
            let idx = a * 11 + b;
            out.push(ok_case(
                category,
                format!("oop_two_objects_{idx}"),
                format!(
                    "object A\n    has value default {a}\nend\nobject B\n    has value default {b}\nend\nsay A.value\nsay B.value\nsay A.value + B.value\nsay A.value * B.value\n"
                ),
                vec![
                    a.to_string(),
                    b.to_string(),
                    (a + b).to_string(),
                    (a * b).to_string(),
                ],
                false,
            ));
        }
    }

    // One method calling another through `this`.
    for a in 0..=12i64 {
        for b in 0..=12i64 {
            let idx = a * 13 + b;
            out.push(ok_case(
                category,
                format!("oop_this_method_{idx}"),
                format!(
                    "object Chain\n    has base default {a}\n    to can one()\n        give back this.base + 1\n    end\n    to can two()\n        give back this.one() + {b}\n    end\nend\nsay Chain.one()\nsay Chain.two()\n"
                ),
                vec![(a + 1).to_string(), (a + b + 1).to_string()],
                false,
            ));
        }
    }

    // Nested object declarations.
    for i in 0..20i64 {
        let outer = i % 7 + 1;
        let inner = (i * 2) % 7 + 1;
        out.push(ok_case(
            category,
            format!("oop_nested_decl_{i}"),
            format!(
                "object Outer{i}\n    has o default {outer}\n    object Inner{i}\n        has i default {inner}\n    end\n    expect Inner{i}.i to be {inner}\nend\nsay Outer{i}.o\n"
            ),
            vec![outer.to_string()],
            false,
        ));
    }

    // Field arithmetic with a method parameter.
    for a in 0..=6i64 {
        for b in 0..=6i64 {
            for c in 0..=6i64 {
                let idx = (a * 7 + b) * 7 + c;
                out.push(ok_case(
                    category,
                    format!("oop_field_arith_{idx}"),
                    format!(
                        "object Formula\n    has a default {a}\n    has b default {b}\n    to can compute(x)\n        give back (this.a + x) * this.b\n    end\nend\nsay Formula.compute({c})\n"
                    ),
                    vec![((a + c) * b).to_string()],
                    false,
                ));
            }
        }
    }

    out
}

fn generated_errors() -> Vec<Case> {
    let mut out = Vec::new();
    let category = Category::Errors;

    // Unterminated strings at different lines.
    for i in 0..=120i64 {
        let source = match i % 3 {
            0 => format!("say \"unterminated {i}\n"),
            1 => format!("set x to {i}\nsay \"unterminated {i}\n"),
            _ => format!("// comment {i}\nsay \"open {i}\n"),
        };
        out.push(err_case(
            category,
            format!("err_lexer_unterminated_{i}"),
            source,
            "LexerError",
            Some("Unterminated string"),
            false,
        ));
    }

    // Malformed unicode escapes.
    let invalid_escapes = [
        "\\u12", "\\u123", "\\u123G", "\\uGGGG", "\\u0x12", "\\u 123", "\\u+123", "\\u-123",
        "\\u1", "\\u", "\\u000", "\\uZZZZ", "\\u12 3", "\\u12-3",
    ];
    for (i, escape) in invalid_escapes.iter().enumerate() {
        for (form, source) in [
            format!("set s to \"{escape}\"\n"),
            format!("say \"{escape}\"\n"),
            format!("say \"before {escape} after\"\n"),
        ]
        .into_iter()
        .enumerate()
        {
            out.push(err_case(
                category,
                format!("err_lexer_unicode_{i}_{form}"),
                source,
                "LexerError",
                None,
                false,
            ));
        }
    }

    // Missing `end` for every block-opening form, at every line offset.
    let openers: [(&str, &str); 8] = [
        ("if", "if yes then\n    say 1\n"),
        ("while", "while no\n    say 1\n"),
        ("for", "for each i in [1, 2]\n    say i\n"),
        ("repeat", "repeat 3 times\n    say 1\n"),
        ("to", "to f()\n    give back 1\n"),
        ("object", "object O\n    has x default 1\n"),
        ("try", "try\n    say 1\ncatch error\n    say 2\n"),
        (
            "module",
            "module M\n    to f()\n        give back 1\n    end\n",
        ),
    ];
    for (opener, snippet) in openers {
        for prefix in 0..=20i64 {
            let mut source = String::new();
            for k in 0..prefix {
                source.push_str(&format!("set p{k} to {k}\n"));
            }
            source.push_str(snippet);
            out.push(err_case(
                category,
                format!("err_parser_missing_end_{opener}_{prefix}"),
                source,
                "ParserError",
                None,
                false,
            ));
        }
    }

    // Missing `then` on an if.
    for i in 0..40i64 {
        out.push(err_case(
            category,
            format!("err_parser_missing_then_{i}"),
            format!("set n to {i}\nif n < 10\n    say n\nend\n"),
            "ParserError",
            Some("Expected 'then' but got 'say'"),
            false,
        ));
    }

    // Reserved or non-identifier characters where a variable name is required.
    for i in 0..40i64 {
        out.push(err_case(
            category,
            format!("err_parser_bad_variable_{i}"),
            format!("set {i} to {i}\n"),
            "ParserError",
            Some("Expected variable name"),
            false,
        ));
    }
    let reserved_words = [
        "back", "to", "if", "for", "while", "object", "end", "then", "repeat", "unless",
    ];
    for (i, word) in reserved_words.iter().enumerate() {
        for (form, source) in [
            format!("set {word} to 1\n"),
            format!("set x to 1\nset {word} to 2\n"),
        ]
        .into_iter()
        .enumerate()
        {
            out.push(err_case(
                category,
                format!("err_parser_reserved_{i}_{form}"),
                source,
                "ParserError",
                None,
                false,
            ));
        }
    }

    // Incomplete expressions.
    let incomplete_ops = ["+", "*", "-", "/", "%"];
    for i in 0..40i64 {
        let op = incomplete_ops[(i as usize) % incomplete_ops.len()];
        out.push(err_case(
            category,
            format!("err_parser_incomplete_expr_{i}"),
            format!("say {i} {op}\n"),
            "ParserError",
            None,
            false,
        ));
    }

    // Unclosed list literal.
    for i in 0..35i64 {
        out.push(err_case(
            category,
            format!("err_parser_unclosed_list_{i}"),
            format!("set xs to [1, 2, {i}\nsay length(xs)\n"),
            "ParserError",
            None,
            false,
        ));
    }

    // Unknown variables in every expression position.
    for i in 0..=99i64 {
        let name = format!("missing_var_{i}");
        let cases: [(String, String); 6] = [
            (
                format!("set x to {name} + 1\n"),
                format!("Unknown variable '{name}'"),
            ),
            (
                format!("say unknown_{i}\n"),
                format!("Unknown variable 'unknown_{i}'"),
            ),
            (
                format!("set xs to [1, unknown_{i}]\n"),
                format!("Unknown variable 'unknown_{i}'"),
            ),
            (
                format!("say \"text {{{name}}}\"\n"),
                format!("Unknown variable '{name}'"),
            ),
            (
                format!("say length(unknown_len_{i})\n"),
                format!("Unknown variable 'unknown_len_{i}'"),
            ),
            (
                format!("if unknown_cond_{i} then\n    say 1\nend\n"),
                format!("Unknown variable 'unknown_cond_{i}'"),
            ),
        ];
        for (form, (source, message)) in cases.into_iter().enumerate() {
            out.push(err_case(
                category,
                format!("err_analyzer_unknown_{i}_{form}"),
                source,
                "AnalyzerError",
                Some(&message),
                false,
            ));
        }
    }
    for i in 0..60i64 {
        let message = format!("Unknown variable 'ghost_{i}'");
        out.push(err_case(
            category,
            format!("err_analyzer_function_unknown_{i}"),
            format!("to f(x)\n    give back x + ghost_{i}\nend\nsay f(1)\n"),
            "AnalyzerError",
            Some(&message),
            false,
        ));
    }
    for i in 0..40i64 {
        let message = format!("Unknown variable 'ghost_c_{i}'");
        out.push(err_case(
            category,
            format!("err_analyzer_function_condition_{i}"),
            format!(
                "to g()\n    if ghost_c_{i} then\n        give back 1\n    end\n    give back 0\nend\nsay g()\n"
            ),
            "AnalyzerError",
            Some(&message),
            false,
        ));
    }
    for i in 0..30i64 {
        let mut source = String::new();
        for k in 0..(i % 5) {
            source.push_str(&format!("set p{k} to {k}\n"));
        }
        source.push_str("say this\n");
        out.push(err_case(
            category,
            format!("err_analyzer_this_{i}"),
            source,
            "AnalyzerError",
            Some("Unknown variable 'this'"),
            false,
        ));
    }

    // Adding numbers and non-numbers in both orders.
    let add_texts = ["x", "a", "", "世界", "hello", "5"];
    for n in 0..=9i64 {
        for (ti, text) in add_texts.iter().enumerate() {
            let literal = escape_redblue_text(text);
            out.push(err_case(
                category,
                format!("err_runtime_add_num_text_{n}_{ti}"),
                format!("say {n} + \"{literal}\"\n"),
                "RuntimeError",
                Some("Cannot add non-numbers"),
                false,
            ));
            out.push(err_case(
                category,
                format!("err_runtime_add_text_num_{n}_{ti}"),
                format!("say \"{literal}\" + {n}\n"),
                "RuntimeError",
                Some("Cannot add non-numbers"),
                false,
            ));
        }
        for (bi, boolean) in ["yes", "no"].iter().enumerate() {
            out.push(err_case(
                category,
                format!("err_runtime_add_num_bool_{n}_{bi}"),
                format!("say {n} + {boolean}\n"),
                "RuntimeError",
                Some("Cannot add non-numbers"),
                false,
            ));
            out.push(err_case(
                category,
                format!("err_runtime_add_bool_num_{n}_{bi}"),
                format!("say {boolean} + {n}\n"),
                "RuntimeError",
                Some("Cannot add non-numbers"),
                false,
            ));
        }
    }

    // Division and modulo by zero.
    for n in 0..=99i64 {
        out.push(err_case(
            category,
            format!("err_runtime_div_zero_{n}"),
            format!("say {n} / 0\n"),
            "RuntimeError",
            Some("Division by zero"),
            false,
        ));
    }
    for n in 0..=79i64 {
        out.push(err_case(
            category,
            format!("err_runtime_mod_zero_{n}"),
            format!("say {n} % 0\n"),
            "RuntimeError",
            Some("Modulo by zero"),
            false,
        ));
    }

    // Out-of-bounds list indexing.
    for len in 1..=15i64 {
        let list = int_list(&(1..=len).collect::<Vec<_>>());
        for (bi, bad) in [len, len + 1, len + 5, 99, 1000].iter().enumerate() {
            let message = format!(
                "Index {bad} is out of bounds: length is {len}, valid indexes are 0 to {}",
                len - 1
            );
            out.push(err_case(
                category,
                format!("err_runtime_index_{len}_{bi}"),
                format!("set xs to {list}\nsay xs[{bad}]\n"),
                "RuntimeError",
                Some(&message),
                false,
            ));
        }
    }

    // `length` on non-collection values.
    out.push(err_case(
        category,
        "err_runtime_length_nothing",
        "say length(nothing)\n",
        "RuntimeError",
        Some("length requires a list or text"),
        false,
    ));
    for n in 0..=50i64 {
        out.push(err_case(
            category,
            format!("err_runtime_length_number_{n}"),
            format!("say length({n})\n"),
            "RuntimeError",
            Some("length requires a list or text"),
            false,
        ));
    }

    // Unknown function names.
    for i in 0..=250i64 {
        let message = format!("Unknown function 'missing_fn_{i}'");
        out.push(err_case(
            category,
            format!("err_runtime_unknown_fn_{i}"),
            format!("say missing_fn_{i}(1)\n"),
            "RuntimeError",
            Some(&message),
            false,
        ));
    }

    // break / skip outside a loop.
    for i in 0..50i64 {
        out.push(err_case(
            category,
            format!("err_runtime_break_{i}"),
            format!("set x to {i}\nbreak\n"),
            "RuntimeError",
            Some("'break' is only valid inside a loop"),
            false,
        ));
        out.push(err_case(
            category,
            format!("err_runtime_skip_{i}"),
            format!("set x to {i}\nskip\n"),
            "RuntimeError",
            Some("'skip' is only valid inside a loop"),
            false,
        ));
    }

    // Constant assignment, duplicate constants and objects.
    for i in 0..80i64 {
        let message = format!("Cannot assign to constant 'C{i}'");
        out.push(err_case(
            category,
            format!("err_runtime_const_assign_{i}"),
            format!("constant C{i} to {i}\nset C{i} to {}\n", i + 1),
            "RuntimeError",
            Some(&message),
            false,
        ));
    }
    for i in 0..60i64 {
        let message = format!("Constant 'D{i}' is already declared");
        out.push(err_case(
            category,
            format!("err_runtime_dup_const_{i}"),
            format!("constant D{i} to 1\nconstant D{i} to 2\n"),
            "RuntimeError",
            Some(&message),
            false,
        ));
        let message = format!("Object 'O{i}' is already declared");
        out.push(err_case(
            category,
            format!("err_runtime_dup_object_{i}"),
            format!("object O{i}\nend\nobject O{i}\nend\n"),
            "RuntimeError",
            Some(&message),
            false,
        ));
    }

    // Missing modules.
    for i in 0..80i64 {
        let message = format!("Cannot find module 'MissingMod{i}'");
        out.push(err_case(
            category,
            format!("err_runtime_missing_module_{i}"),
            format!("import MissingMod{i}\n"),
            "RuntimeError",
            Some(&message),
            false,
        ));
    }

    // Runtime errors from stdlib argument validation.
    for i in 0..80i64 {
        out.push(err_case(
            category,
            format!("err_runtime_split_{i}"),
            format!("say split(\"abc{i}\", \"\")\n"),
            "RuntimeError",
            Some("split has no answer for these arguments"),
            false,
        ));
        out.push(err_case(
            category,
            format!("err_runtime_json_{i}"),
            format!("import json\nset x to json.parse(\"not json {i}\")\n"),
            "RuntimeError",
            None,
            false,
        ));
        let bad_hex = format!("{}zz", "68".repeat(i as usize % 5));
        out.push(err_case(
            category,
            format!("err_runtime_hex_{i}"),
            format!("import hex\nsay hex.decode(\"{bad_hex}\")\n"),
            "RuntimeError",
            None,
            false,
        ));
    }

    // Position conformance: the same error class at varying lines and nesting.
    for i in 0..30i64 {
        let mut prefix = String::new();
        for k in 0..(i % 6) {
            prefix.push_str(&format!("set p{k} to {k}\n"));
        }
        let prefix_lines = (i % 6) as usize;
        out.push(err_case_at(
            category,
            format!("err_position_lexer_{i}"),
            format!("{prefix}say \"unterminated {i}\n"),
            "LexerError",
            Some("Unterminated string"),
            (prefix_lines + 1, 5),
            false,
        ));
        out.push(err_case_at(
            category,
            format!("err_position_parser_{i}"),
            format!("{prefix}if yes\n    say 1\nend\n"),
            "ParserError",
            Some("Expected 'then' but got 'say'"),
            (prefix_lines + 2, 5),
            false,
        ));
        let message = format!("Unknown variable 'unknown_line_{i}'");
        out.push(err_case_at(
            category,
            format!("err_position_analyzer_{i}"),
            format!("{prefix}say unknown_line_{i}\n"),
            "AnalyzerError",
            Some(&message),
            (prefix_lines + 1, 5),
            false,
        ));
        out.push(err_case_at(
            category,
            format!("err_position_runtime_{i}"),
            format!("{prefix}say {i} / 0\n"),
            "RuntimeError",
            Some("Division by zero"),
            (prefix_lines + 1, 1),
            false,
        ));
        out.push(err_case_at(
            category,
            format!("err_position_runtime_nested_{i}"),
            format!("{prefix}if yes then\n    say {i} / 0\nend\n"),
            "RuntimeError",
            Some("Division by zero"),
            (prefix_lines + 2, 5),
            false,
        ));
    }

    out
}

// ---------------------------------------------------------------------------
// Comparisons: expected answer first, then engine against engine. A mismatch
// is always a `Result::Err` so a broken comparator cannot pass silently.
// ---------------------------------------------------------------------------

fn verify_outcome(outcome: &Outcome, expected: &Expected) -> Result<(), String> {
    match expected {
        Expected::Output {
            output: expected_lines,
            value: expected_value,
        } => {
            if outcome.output != *expected_lines {
                return Err(format!(
                    "expected output {:?}, got {:?}",
                    expected_lines, outcome.output
                ));
            }
            match &outcome.result {
                Ok(value) => {
                    if value != expected_value {
                        return Err(format!(
                            "expected returned value {expected_value:?}, got {value:?}"
                        ));
                    }
                    Ok(())
                }
                Err(failure) => Err(format!(
                    "expected success printing {:?} and returning {expected_value:?}, got failure {}",
                    expected_lines,
                    vm::show(failure)
                )),
            }
        }
        Expected::Failure {
            label,
            message,
            output,
            position,
            ..
        } => match &outcome.result {
            Err(failure) => {
                let actual_label = match failure {
                    Failure::Label { label, .. } => label.as_str(),
                };
                if actual_label != *label {
                    return Err(format!(
                        "expected failure label {label}, got {}",
                        vm::show(failure)
                    ));
                }
                if let Some(expected_message) = message {
                    if failure.message() != expected_message {
                        return Err(format!(
                            "expected message {expected_message:?}, got {:?}",
                            failure.message()
                        ));
                    }
                }
                if let Some((expected_line, expected_column)) = position {
                    let Some((actual_line, actual_column)) = failure.position() else {
                        return Err(format!(
                            "expected position {expected_line}:{expected_column}, got none for {}",
                            vm::show(failure)
                        ));
                    };
                    if actual_line != *expected_line {
                        return Err(format!(
                            "expected failure on line {expected_line}, got {}",
                            vm::show(failure)
                        ));
                    }
                    if failure.column_exact() {
                        if actual_column != *expected_column {
                            return Err(format!(
                                "expected failure at {expected_line}:{expected_column}, got {}",
                                vm::show(failure)
                            ));
                        }
                    } else if actual_column != 1 {
                        return Err(format!(
                            "a line-granular engine must report column 1, got {}",
                            vm::show(failure)
                        ));
                    }
                }
                if outcome.output != *output {
                    return Err(format!(
                        "expected output {:?} before failure, got {:?}",
                        output, outcome.output
                    ));
                }
                Ok(())
            }
            Ok(value) => Err(format!(
                "expected failure {label}, got success with {value:?}"
            )),
        },
    }
}

fn compare_pair(tree: &Outcome, bytecode: &Outcome, expected: &Expected) -> Result<(), String> {
    verify_outcome(tree, expected).map_err(|reason| format!("tree-walk: {reason}"))?;
    verify_outcome(bytecode, expected).map_err(|reason| format!("bytecode: {reason}"))?;
    if !tree.agrees_within_format_limits(bytecode) {
        return Err(format!(
            "engine divergence: tree-walk={tree:?}, bytecode={bytecode:?}"
        ));
    }
    Ok(())
}

fn verify_source(source: &str, expected: &Expected) -> Result<(Outcome, Outcome), String> {
    let tree = vm::tree_walk(source);
    let bytecode = vm::bytecode(source);
    compare_pair(&tree, &bytecode, expected)?;
    Ok((tree, bytecode))
}

fn verify_case(case: &Case) -> Result<(Outcome, Outcome), String> {
    verify_source(&case.source, &case.expected)
        .map_err(|reason| format!("{} ({}): {reason}", case.name, case.category.name()))
}

fn verify_category(category: Category) -> Result<usize, String> {
    let cases = cases_for(category);
    for case in &cases {
        verify_case(case)?;
    }
    Ok(cases.len())
}

// ---------------------------------------------------------------------------
// CLI differential comparison: actual `rb run` against `rb compile` + `rb vm`.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct CliFailure {
    /// `<Label>: <message>` with the `Error: ` prefix removed.
    title: String,
    line: Option<usize>,
    column: Option<usize>,
    /// Whether the engine that reported this could name the **column** of the
    /// failure, mirroring `Failure::column_exact` in `tests/common/vm.rs`.
    column_exact: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CliOutcome {
    stdout: Vec<String>,
    result: Result<(), CliFailure>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CliCaseObservation {
    run: CliOutcome,
    /// `rb run --interpreter`, the tree-walking differential reference. Unlike
    /// the default bytecode engine, it can name the exact runtime column.
    interpreter: CliOutcome,
    compile: Result<(), CliFailure>,
    vm: Option<CliOutcome>,
}

struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Scratch {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/tmp")
            .join(format!("spec-conformance-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("the scratch directory should be creatable");
        Scratch { dir }
    }

    fn invoke(&self, args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_rb"))
            .args(args)
            .current_dir(&self.dir)
            .env_clear()
            .env("NO_COLOR", "1")
            .env("REDBLUE_COLOR", "never")
            .env("TERM", "dumb")
            .output()
            .expect("the rb binary should start")
    }

    fn observe(&self, case: &Case) -> CliCaseObservation {
        let source = self.dir.join(format!("{}.rb", case.name));
        let chunk = self.dir.join(format!("{}.rbc", case.name));
        fs::write(&source, &case.source).expect("the case source should be writable");
        let _ = fs::remove_file(&chunk);
        let source_arg = source.to_string_lossy().into_owned();
        let chunk_arg = chunk.to_string_lossy().into_owned();

        // `rb run` defaults to the bytecode VM, so a runtime failure is
        // line-granular and reports column 1 like `rb vm`; a frontend refusal
        // still carries the exact source column. `rb run --interpreter` is the
        // tree-walking differential reference and keeps exact runtime columns.
        // `rb compile` refuses the source it has in front of it, so it is
        // column-exact. `rb vm` runs line-granular bytecode instructions and
        // reports column 1.
        let run = normalize_run_cli(&self.invoke(&["run", &source_arg]));
        let interpreter = normalize_cli(&self.invoke(&["run", "--interpreter", &source_arg]), true);
        let compiled = self.invoke(&["compile", &source_arg, "-o", &chunk_arg]);
        let compile = if compiled.status.success() {
            Ok(())
        } else {
            Err(cli_failure_of(&compiled.stderr, true))
        };
        let vm = if compile.is_ok() && chunk.exists() {
            Some(normalize_cli(&self.invoke(&["vm", &chunk_arg]), false))
        } else {
            None
        };
        CliCaseObservation {
            run,
            interpreter,
            compile,
            vm,
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn cli_failure_of(stderr: &[u8], column_exact: bool) -> CliFailure {
    let text = String::from_utf8_lossy(stderr);
    let first = text.lines().next().unwrap_or("").trim_end();
    let title = first.strip_prefix("Error: ").unwrap_or(first).to_string();
    let (line, column) = diagnostic_position(&text)
        .map(|(line, column)| (Some(line), Some(column)))
        .unwrap_or((None, None));
    CliFailure {
        title,
        line,
        column,
        column_exact,
    }
}

/// Reads the `line:column` at the end of the first `--> ...` diagnostic line.
fn diagnostic_position(stderr: &str) -> Option<(usize, usize)> {
    let marker = stderr.lines().find(|line| line.contains("-->"))?;
    let tail = marker.split_once("-->")?.1.trim();
    let mut parts = tail.rsplitn(3, ':');
    let column = parts.next()?.trim().parse().ok()?;
    let line = parts.next()?.trim().parse().ok()?;
    Some((line, column))
}

/// Normalizes a default `rb run` diagnostic.
///
/// The bytecode VM reports runtime failures at column 1, as `rb vm` does,
/// while a lexer, parser or analyzer refusal still names its exact column.
fn normalize_run_cli(output: &std::process::Output) -> CliOutcome {
    let mut outcome = normalize_cli(output, false);
    if let Err(failure) = &mut outcome.result {
        failure.column_exact = matches!(
            failure.title.split_once(':').map(|(label, _)| label),
            Some("LexerError" | "ParserError" | "AnalyzerError")
        );
    }
    outcome
}

fn normalize_cli(output: &std::process::Output, column_exact: bool) -> CliOutcome {
    let stdout_text = String::from_utf8_lossy(&output.stdout);
    let stdout = stdout_text.lines().map(str::to_string).collect();
    if output.status.success() {
        CliOutcome {
            stdout,
            result: Ok(()),
        }
    } else {
        CliOutcome {
            stdout,
            result: Err(cli_failure_of(&output.stderr, column_exact)),
        }
    }
}

fn cli_title_matches(title: &str, label: &str, message: Option<&str>) -> bool {
    let Some(actual_message) = title.strip_prefix(&format!("{label}: ")) else {
        return false;
    };
    message.is_none_or(|expected| actual_message == expected)
}

fn same_cli_column(left: &CliFailure, right: &CliFailure) -> bool {
    match (left.column, right.column) {
        (Some(left_column), Some(right_column)) => match (left.column_exact, right.column_exact) {
            (true, true) => left_column == right_column,
            (false, false) => left_column == 1 && right_column == 1,
            (false, true) => left_column == 1,
            (true, false) => right_column == 1,
        },
        (None, None) => true,
        _ => false,
    }
}

fn cli_failures_agree(left: &CliFailure, right: &CliFailure) -> bool {
    left.title == right.title
        && match (left.line, right.line) {
            (Some(left_line), Some(right_line)) => {
                left_line == right_line && same_cli_column(left, right)
            }
            (None, None) => same_cli_column(left, right),
            _ => false,
        }
}

fn compare_cli_engines(run: &CliOutcome, vm_outcome: &CliOutcome) -> Result<(), String> {
    if run.stdout != vm_outcome.stdout {
        return Err(format!(
            "CLI stdout divergence: rb run={:?}, rb vm={:?}",
            run.stdout, vm_outcome.stdout
        ));
    }
    match (&run.result, &vm_outcome.result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(run_failure), Err(vm_failure)) => {
            if !cli_failures_agree(run_failure, vm_failure) {
                return Err(format!(
                    "CLI failure divergence: rb run={run_failure:?}, rb vm={vm_failure:?}"
                ));
            }
            Ok(())
        }
        (run_result, vm_result) => Err(format!(
            "CLI outcome divergence: rb run={run_result:?}, rb vm={vm_result:?}"
        )),
    }
}

fn check_cli_failure(
    stage: &str,
    failure: &CliFailure,
    expected_label: &str,
    expected_message: Option<&str>,
    expected_position: Option<(usize, usize)>,
) -> Result<(), String> {
    if !cli_title_matches(&failure.title, expected_label, expected_message) {
        return Err(format!(
            "{stage} reported {:?}, expected {expected_label}: {expected_message:?}",
            failure.title
        ));
    }
    let Some(line) = failure.line else {
        return Err(format!(
            "{stage} failure {:?} carried no source position",
            failure.title
        ));
    };
    let Some(column) = failure.column else {
        return Err(format!(
            "{stage} failure {:?} carried no source column",
            failure.title
        ));
    };
    if let Some((expected_line, expected_column)) = expected_position {
        if line != expected_line {
            return Err(format!(
                "{stage} reported failure on line {line}, expected line {expected_line}"
            ));
        }
        if failure.column_exact {
            if column != expected_column {
                return Err(format!(
                    "{stage} reported failure at {line}:{column}, expected {expected_line}:{expected_column}"
                ));
            }
        } else if column != 1 {
            return Err(format!(
                "{stage} line-granular failure must report column 1, got {line}:{column}"
            ));
        }
    }
    Ok(())
}

fn check_cli_case(case: &Case, observed: &CliCaseObservation) -> Result<(), String> {
    let context = |reason: String| format!("{} (cli): {reason}", case.name);
    match &case.expected {
        Expected::Output {
            output: expected_lines,
            ..
        } => {
            if observed.run.result.is_err() {
                return Err(context(format!("rb run failed: {:?}", observed.run.result)));
            }
            if observed.run.stdout != *expected_lines {
                return Err(context(format!(
                    "rb run printed {:?}, expected {:?}",
                    observed.run.stdout, expected_lines
                )));
            }
            if observed.interpreter.result.is_err() {
                return Err(context(format!(
                    "rb run --interpreter failed: {:?}",
                    observed.interpreter.result
                )));
            }
            if observed.interpreter.stdout != *expected_lines {
                return Err(context(format!(
                    "rb run --interpreter printed {:?}, expected {:?}",
                    observed.interpreter.stdout, expected_lines
                )));
            }
            compare_cli_engines(&observed.run, &observed.interpreter).map_err(context)?;
            if let Err(compile_failure) = &observed.compile {
                return Err(context(format!(
                    "rb compile refused a valid program: {compile_failure:?}"
                )));
            }
            let vm_outcome = observed
                .vm
                .as_ref()
                .ok_or_else(|| context("rb vm was not run after compile".to_string()))?;
            if vm_outcome.result.is_err() {
                return Err(context(format!("rb vm failed: {:?}", vm_outcome.result)));
            }
            compare_cli_engines(&observed.run, vm_outcome).map_err(context)?;
        }
        Expected::Failure {
            label,
            message,
            cli_output,
            position,
            ..
        } => {
            let label: &str = label;
            let message = message.as_deref();
            let expected_position = *position;
            if observed.run.stdout != *cli_output {
                return Err(context(format!(
                    "rb run printed {:?} before failing, expected {:?}",
                    observed.run.stdout, cli_output
                )));
            }
            let run_failure = observed
                .run
                .result
                .as_ref()
                .err()
                .ok_or_else(|| context("rb run accepted a refused program".to_string()))?;
            check_cli_failure("rb run", run_failure, label, message, expected_position)
                .map_err(context)?;
            if observed.interpreter.stdout != *cli_output {
                return Err(context(format!(
                    "rb run --interpreter printed {:?} before failing, expected {:?}",
                    observed.interpreter.stdout, cli_output
                )));
            }
            let interpreter_failure =
                observed.interpreter.result.as_ref().err().ok_or_else(|| {
                    context("rb run --interpreter accepted a refused program".to_string())
                })?;
            check_cli_failure(
                "rb run --interpreter",
                interpreter_failure,
                label,
                message,
                expected_position,
            )
            .map_err(context)?;
            if !cli_failures_agree(run_failure, interpreter_failure) {
                return Err(context(format!(
                    "default/interpreter failure divergence: {run_failure:?} vs {interpreter_failure:?}"
                )));
            }
            let frontend = matches!(label, "LexerError" | "ParserError" | "AnalyzerError");
            if frontend {
                let compile_failure = observed.compile.as_ref().err().ok_or_else(|| {
                    context("rb compile accepted a program with a frontend failure".to_string())
                })?;
                check_cli_failure(
                    "rb compile",
                    compile_failure,
                    label,
                    message,
                    expected_position,
                )
                .map_err(context)?;
                if observed.vm.is_some() {
                    return Err(context(
                        "rb vm ran a chunk whose compilation failed".to_string(),
                    ));
                }
                if !cli_failures_agree(run_failure, compile_failure) {
                    return Err(context(format!(
                        "run/compile failure divergence: {run_failure:?} vs {compile_failure:?}"
                    )));
                }
                if !cli_failures_agree(interpreter_failure, compile_failure) {
                    return Err(context(format!(
                        "interpreter/compile failure divergence: {interpreter_failure:?} vs {compile_failure:?}"
                    )));
                }
            } else {
                if let Err(compile_failure) = &observed.compile {
                    return Err(context(format!(
                        "rb compile refused a runtime-failure program: {compile_failure:?}"
                    )));
                }
                let vm_outcome = observed
                    .vm
                    .as_ref()
                    .ok_or_else(|| context("rb vm was not run after compile".to_string()))?;
                if vm_outcome.stdout != *cli_output {
                    return Err(context(format!(
                        "rb vm printed {:?} before failing, expected {:?}",
                        vm_outcome.stdout, cli_output
                    )));
                }
                let vm_failure = vm_outcome
                    .result
                    .as_ref()
                    .err()
                    .ok_or_else(|| context("rb vm accepted a refused program".to_string()))?;
                check_cli_failure("rb vm", vm_failure, label, message, expected_position)
                    .map_err(context)?;
                compare_cli_engines(&observed.run, vm_outcome).map_err(context)?;
            }
        }
    }
    Ok(())
}

fn cli_cases() -> Vec<Case> {
    let mut out = Vec::new();
    for category in Category::ALL {
        let cases = cases_for(category);
        for case in &cases {
            if case.curated {
                out.push(case.clone());
            }
        }
        let generated: Vec<Case> = cases.into_iter().filter(|case| !case.curated).collect();
        if !generated.is_empty() {
            let step = (generated.len() / 7).max(1);
            for (index, case) in generated.into_iter().enumerate() {
                if index % step == 0 {
                    out.push(case);
                }
            }
        }
    }
    out
}

/// A deterministic subset used where evaluating every case a second time would
/// duplicate the category suites without adding coverage: all curated cases,
/// plus one in eight generated cases per category.
fn representative_cases() -> Vec<Case> {
    let mut out = Vec::new();
    for category in Category::ALL {
        let cases = cases_for(category);
        for (index, case) in cases.into_iter().enumerate() {
            if case.curated || index % 8 == 0 {
                out.push(case);
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// The conformance suite proper.
// ---------------------------------------------------------------------------

#[test]
fn spec_corpus_meets_case_floor_and_covers_every_category() {
    let mut total = 0usize;
    let mut names = BTreeSet::new();
    for category in Category::ALL {
        let cases = cases_for(category);
        assert!(!cases.is_empty(), "category {} is empty", category.name());
        assert!(
            cases.iter().any(|case| case.curated),
            "category {} has no curated cases",
            category.name()
        );
        for case in &cases {
            assert_eq!(case.category, category);
            assert!(!case.source.is_empty(), "case {} has no source", case.name);
            assert!(
                names.insert(case.name.clone()),
                "duplicate case name {}",
                case.name
            );
        }
        total += cases.len();
    }
    assert!(
        total >= MIN_TOTAL_CASES,
        "conformance corpus has {total} cases, needs at least {MIN_TOTAL_CASES}"
    );
}

#[test]
fn lexer_conformance_matches_spec_on_both_engines() {
    let count = verify_category(Category::Lexer)
        .unwrap_or_else(|reason| panic!("lexer conformance failed: {reason}"));
    assert!(count >= 500, "lexer category unexpectedly small: {count}");
}

#[test]
fn parser_conformance_matches_spec_on_both_engines() {
    let count = verify_category(Category::Parser)
        .unwrap_or_else(|reason| panic!("parser conformance failed: {reason}"));
    assert!(count >= 500, "parser category unexpectedly small: {count}");
}

#[test]
fn control_flow_conformance_matches_spec_on_both_engines() {
    let count = verify_category(Category::ControlFlow)
        .unwrap_or_else(|reason| panic!("control-flow conformance failed: {reason}"));
    assert!(
        count >= 500,
        "control-flow category unexpectedly small: {count}"
    );
}

#[test]
fn stdlib_conformance_matches_spec_on_both_engines() {
    let count = verify_category(Category::Stdlib)
        .unwrap_or_else(|reason| panic!("stdlib conformance failed: {reason}"));
    assert!(count >= 500, "stdlib category unexpectedly small: {count}");
}

#[test]
fn oop_conformance_matches_spec_on_both_engines() {
    let count = verify_category(Category::Oop)
        .unwrap_or_else(|reason| panic!("object-model conformance failed: {reason}"));
    assert!(
        count >= 500,
        "object-model category unexpectedly small: {count}"
    );
}

#[test]
fn errors_conformance_matches_spec_on_both_engines() {
    let count = verify_category(Category::Errors)
        .unwrap_or_else(|reason| panic!("errors conformance failed: {reason}"));
    assert!(count >= 500, "errors category unexpectedly small: {count}");
}

#[test]
fn cli_run_and_compile_vm_agree_on_differential_sample() {
    let scratch = Scratch::new("cli");
    let cases = cli_cases();
    assert!(
        cases.len() >= 100,
        "CLI differential sample should include all curated cases and generated samples, got {}",
        cases.len()
    );
    for case in &cases {
        let observed = scratch.observe(case);
        check_cli_case(case, &observed).unwrap_or_else(|reason| {
            panic!(
                "CLI differential mismatch: {reason}\n--- source ---\n{}",
                case.source
            )
        });
    }
}

#[test]
fn formatter_and_analyzer_are_consistent_across_the_corpus() {
    for category in Category::ALL {
        for case in cases_for(category) {
            let source = &case.source;
            let expected_failure = match &case.expected {
                Expected::Failure { label, message, .. } => Some((*label, message.as_deref())),
                Expected::Output { .. } => None,
            };
            let tokens = match redblue::lexer::Lexer::tokenize(source) {
                Ok(tokens) => {
                    assert!(
                        !matches!(expected_failure, Some(("LexerError", _))),
                        "case {} should be refused by the lexer",
                        case.name
                    );
                    tokens
                }
                Err(error) => {
                    assert_eq!(
                        expected_failure.map(|(label, _)| label),
                        Some("LexerError"),
                        "case {} unexpectedly refused by the lexer: {}",
                        case.name,
                        error.message()
                    );
                    if let Some((_, Some(message))) = expected_failure {
                        assert_eq!(error.message(), message, "case {}", case.name);
                    }
                    assert_eq!(error.label(), "LexerError", "case {}", case.name);
                    let formatted = redblue::formatter::format(source);
                    assert!(
                        formatted.is_err(),
                        "case {} is lexically invalid but formatter accepted it as {:?}",
                        case.name,
                        formatted
                    );
                    continue;
                }
            };

            let program = match redblue::parser::parse(tokens) {
                Ok(program) => {
                    assert!(
                        !matches!(expected_failure, Some(("ParserError", _))),
                        "case {} should be refused by the parser",
                        case.name
                    );
                    program
                }
                Err(error) => {
                    assert_eq!(
                        expected_failure.map(|(label, _)| label),
                        Some("ParserError"),
                        "case {} unexpectedly refused by the parser: {}",
                        case.name,
                        error.message()
                    );
                    if let Some((_, Some(message))) = expected_failure {
                        assert_eq!(error.message(), message, "case {}", case.name);
                    }
                    assert_eq!(error.label(), "ParserError", "case {}", case.name);
                    let formatted = redblue::formatter::format(source);
                    assert!(
                        formatted.is_err(),
                        "case {} is syntactically invalid but formatter accepted it as {:?}",
                        case.name,
                        formatted
                    );
                    continue;
                }
            };

            let analysis = redblue::analyzer::analyze(&program);
            match analysis {
                Ok(()) => {
                    assert!(
                        !matches!(expected_failure, Some(("AnalyzerError", _))),
                        "case {} should be refused by the analyzer",
                        case.name
                    );
                }
                Err(error) => {
                    assert_eq!(
                        expected_failure.map(|(label, _)| label),
                        Some("AnalyzerError"),
                        "case {} unexpectedly refused by the analyzer: {}",
                        case.name,
                        error.message()
                    );
                    if let Some((_, Some(message))) = expected_failure {
                        assert_eq!(error.message(), message, "case {}", case.name);
                    }
                    assert_eq!(error.label(), "AnalyzerError", "case {}", case.name);
                }
            }

            let formatted = redblue::formatter::format(source).unwrap_or_else(|reason| {
                panic!(
                    "formatter refused a frontend-valid case {}: {reason}",
                    case.name
                )
            });
            assert!(
                !formatted.is_empty(),
                "case {} formatted to empty",
                case.name
            );
            let reformatted = redblue::formatter::format(&formatted).unwrap_or_else(|reason| {
                panic!(
                    "formatter refused its own output for case {}: {reason}",
                    case.name
                )
            });
            assert_eq!(
                reformatted, formatted,
                "formatter is not idempotent on case {}",
                case.name
            );
        }
    }
}

#[test]
fn formatted_programs_preserve_semantics_on_both_engines() {
    let cases = representative_cases();
    let mut checked = 0usize;
    for case in &cases {
        if matches!(
            &case.expected,
            Expected::Failure {
                label: "LexerError" | "ParserError",
                ..
            }
        ) {
            continue;
        }
        let formatted = redblue::formatter::format(&case.source).unwrap_or_else(|reason| {
            panic!(
                "formatter refused frontend-valid case {}: {reason}",
                case.name
            )
        });
        assert_eq!(
            redblue::formatter::format(&formatted).expect("formatted output should re-format"),
            formatted,
            "formatter is not idempotent on case {}",
            case.name
        );
        verify_source(&formatted, &case.expected).unwrap_or_else(|reason| {
            panic!(
                "formatted case {} changed semantics: {reason}\n--- source ---\n{}\n--- formatted ---\n{}",
                case.name, case.source, formatted
            )
        });
        checked += 1;
    }
    assert!(
        checked >= 80,
        "formatter semantic check covered only {checked} cases"
    );
}

#[test]
fn corpus_generation_and_execution_are_deterministic() {
    let mut total = 0usize;
    for category in Category::ALL {
        let first = cases_for(category);
        let second = cases_for(category);
        assert_eq!(
            first,
            second,
            "category {} is not deterministic",
            category.name()
        );
        let mut names = BTreeSet::new();
        for case in &first {
            assert!(
                names.insert(case.name.clone()),
                "category {} has duplicate name {}",
                category.name(),
                case.name
            );
        }
        total += first.len();
    }
    assert!(total >= MIN_TOTAL_CASES);

    let replay: Vec<Case> = representative_cases()
        .into_iter()
        .filter(|case| case.curated)
        .take(24)
        .collect();
    assert!(replay.len() >= 18);
    for case in &replay {
        let (tree_first, byte_first) =
            verify_case(case).unwrap_or_else(|reason| panic!("replay failed: {reason}"));
        let (tree_second, byte_second) =
            verify_case(case).unwrap_or_else(|reason| panic!("second replay failed: {reason}"));
        assert_eq!(
            tree_first, tree_second,
            "tree-walk run changed on {}",
            case.name
        );
        assert_eq!(
            byte_first, byte_second,
            "bytecode run changed on {}",
            case.name
        );
    }
}

// ---------------------------------------------------------------------------
// Mismatch guards: each deliberately corrupts an agreeing result and asserts
// that the comparator reports the divergence.
// ---------------------------------------------------------------------------

#[test]
fn edge_mismatch_guard_detects_output_and_value_divergence() {
    let source = "say 1 + 1\n";
    let expected = Expected::Output {
        output: lines(&["2"]),
        value: Typed::Nothing,
    };
    let tree = vm::tree_walk(source);
    let bytecode = vm::bytecode(source);
    assert!(compare_pair(&tree, &bytecode, &expected).is_ok());

    let mut output_mismatch = bytecode.clone();
    output_mismatch.output = vec!["3".to_string()];
    let err = compare_pair(&tree, &output_mismatch, &expected)
        .expect_err("an output divergence must be rejected by the comparator");
    assert!(
        err.contains("engine divergence") || err.contains("expected output"),
        "{err}"
    );

    assert!(
        verify_outcome(
            &tree,
            &Expected::Output {
                output: lines(&["3"]),
                value: Typed::Nothing,
            }
        )
        .is_err(),
        "a wrong expected stdout must be rejected"
    );

    let mut value_mismatch = bytecode.clone();
    value_mismatch.result = Ok(Typed::Number(2.0));
    let err = compare_pair(&tree, &value_mismatch, &expected)
        .expect_err("a returned-value divergence must be rejected by the comparator");
    assert!(
        err.contains("engine divergence") || err.contains("expected returned value"),
        "{err}"
    );

    let wrong_value = Expected::Output {
        output: lines(&["2"]),
        value: Typed::Number(2.0),
    };
    let err = verify_outcome(&tree, &wrong_value).expect_err(
        "a wrong expected returned value must be rejected even when both engines agree",
    );
    assert!(err.contains("expected returned value"), "{err}");
}

#[test]
fn edge_mismatch_guard_detects_failure_message_label_and_position_divergence() {
    let source = "say 1 / 0\n";
    let expected = Expected::Failure {
        label: "RuntimeError",
        message: Some("Division by zero".to_string()),
        output: Vec::new(),
        cli_output: Vec::new(),
        position: Some((1, 1)),
    };
    let tree = vm::tree_walk(source);
    let bytecode = vm::bytecode(source);
    assert!(compare_pair(&tree, &bytecode, &expected).is_ok());

    let mut message_mismatch = bytecode.clone();
    match &mut message_mismatch.result {
        Err(Failure::Label { message, .. }) => *message = "Division by zero!".to_string(),
        other => panic!("expected runtime failure, got {other:?}"),
    }
    assert!(
        compare_pair(&tree, &message_mismatch, &expected).is_err(),
        "a failure-message divergence must be rejected"
    );
    let err = verify_outcome(
        &tree,
        &Expected::Failure {
            label: "RuntimeError",
            message: Some("Division by zero!".to_string()),
            output: Vec::new(),
            cli_output: Vec::new(),
            position: Some((1, 1)),
        },
    )
    .expect_err("a wrong expected failure message must be rejected");
    assert!(err.contains("expected message"), "{err}");

    let wrong_position = Expected::Failure {
        label: "RuntimeError",
        message: Some("Division by zero".to_string()),
        output: Vec::new(),
        cli_output: Vec::new(),
        position: Some((2, 1)),
    };
    let err = verify_outcome(&tree, &wrong_position)
        .expect_err("a wrong expected failure position must be rejected");
    assert!(err.contains("expected failure on line"), "{err}");

    let mut label_mismatch = bytecode.clone();
    match &mut label_mismatch.result {
        Err(Failure::Label { label, .. }) => *label = "ParserError".to_string(),
        other => panic!("expected runtime failure, got {other:?}"),
    }
    assert!(
        verify_outcome(&label_mismatch, &expected).is_err(),
        "a failure-label divergence must be rejected"
    );

    let mut position_mismatch = bytecode.clone();
    match &mut position_mismatch.result {
        Err(Failure::Label { position, .. }) => *position = Some((7, 1)),
        other => panic!("expected runtime failure, got {other:?}"),
    }
    let err = compare_pair(&tree, &position_mismatch, &expected)
        .expect_err("a failure-position divergence must be rejected");
    assert!(
        err.contains("engine divergence") || err.contains("expected failure on line"),
        "{err}"
    );

    let moved_column = match &bytecode.result {
        Err(failure) => failure.with_column(2),
        other => panic!("expected runtime failure, got {other:?}"),
    };
    let mut column_mismatch = bytecode.clone();
    column_mismatch.result = Err(moved_column);
    let err = compare_pair(&tree, &column_mismatch, &expected)
        .expect_err("a moved failure column must be rejected");
    assert!(
        err.contains("engine divergence")
            || err.contains("line-granular engine must report column 1"),
        "{err}"
    );

    let mut unexpected_success = bytecode.clone();
    unexpected_success.result = Ok(Typed::Nothing);
    assert!(
        verify_outcome(&unexpected_success, &expected).is_err(),
        "a success where a failure was expected must be rejected"
    );
}

#[test]
fn edge_cli_differential_pins_interpreter_column_while_default_stays_line_granular() {
    let case = err_case_at(
        Category::Errors,
        "cli_guard_column_differential",
        "set x to 1\n",
        "RuntimeError",
        Some("Boom"),
        (1, 5),
        true,
    );
    let granular = CliFailure {
        title: "RuntimeError: Boom".to_string(),
        line: Some(1),
        column: Some(1),
        column_exact: false,
    };
    let exact = CliFailure {
        column: Some(5),
        column_exact: true,
        ..granular.clone()
    };
    let observed = CliCaseObservation {
        run: CliOutcome {
            stdout: Vec::new(),
            result: Err(granular.clone()),
        },
        interpreter: CliOutcome {
            stdout: Vec::new(),
            result: Err(exact.clone()),
        },
        compile: Ok(()),
        vm: Some(CliOutcome {
            stdout: Vec::new(),
            result: Err(granular.clone()),
        }),
    };
    assert!(
        check_cli_case(&case, &observed).is_ok(),
        "default rb run at column 1 and --interpreter at the exact expected column must agree"
    );

    let mut interpreter_drift = observed.clone();
    interpreter_drift.interpreter.result = Err(CliFailure {
        column: Some(4),
        ..exact
    });
    assert!(
        check_cli_case(&case, &interpreter_drift).is_err(),
        "an interpreter runtime column that drifts from the expected column must be rejected"
    );

    let mut default_drift = observed.clone();
    default_drift.run.result = Err(CliFailure {
        column: Some(5),
        ..granular
    });
    assert!(
        check_cli_case(&case, &default_drift).is_err(),
        "a line-granular default runtime failure must report column 1"
    );
}

#[test]
fn edge_mismatch_guard_detects_cli_stdout_title_and_position_divergence() {
    let failure_case = err_case_at(
        Category::Errors,
        "cli_guard_failure",
        "say 1 / 0\n",
        "RuntimeError",
        Some("Division by zero"),
        (1, 1),
        true,
    );
    let failure = CliFailure {
        title: "RuntimeError: Division by zero".to_string(),
        line: Some(1),
        column: Some(1),
        column_exact: true,
    };
    let failing = CliOutcome {
        stdout: Vec::new(),
        result: Err(failure.clone()),
    };
    let observed = CliCaseObservation {
        run: failing.clone(),
        interpreter: failing.clone(),
        compile: Ok(()),
        vm: Some(failing.clone()),
    };
    assert!(check_cli_case(&failure_case, &observed).is_ok());

    let mut interpreter_column_mismatch = observed.clone();
    interpreter_column_mismatch.interpreter.result = Err(CliFailure {
        column: Some(2),
        column_exact: true,
        ..failure.clone()
    });
    assert!(
        check_cli_case(&failure_case, &interpreter_column_mismatch).is_err(),
        "an interpreter runtime column differing from the curated expectation must be rejected"
    );

    let mut line_mismatch = observed.clone();
    if let Some(vm_outcome) = &mut line_mismatch.vm {
        vm_outcome.result = Err(CliFailure {
            line: Some(2),
            ..failure.clone()
        });
    }
    assert!(
        check_cli_case(&failure_case, &line_mismatch).is_err(),
        "a CLI diagnostic line divergence must be rejected"
    );

    let mut column_mismatch = observed.clone();
    if let Some(vm_outcome) = &mut column_mismatch.vm {
        vm_outcome.result = Err(CliFailure {
            column: Some(2),
            column_exact: false,
            ..failure.clone()
        });
    }
    assert!(
        check_cli_case(&failure_case, &column_mismatch).is_err(),
        "a CLI diagnostic column divergence must be rejected"
    );

    let mut wrong_run_position = observed.clone();
    wrong_run_position.run.result = Err(CliFailure {
        column: Some(2),
        column_exact: true,
        ..failure.clone()
    });
    assert!(
        check_cli_case(&failure_case, &wrong_run_position).is_err(),
        "a CLI diagnostic position differing from the curated expectation must be rejected"
    );

    let mut title_mismatch = observed.clone();
    if let Some(vm_outcome) = &mut title_mismatch.vm {
        vm_outcome.result = Err(CliFailure {
            title: "RuntimeError: Division by zero!".to_string(),
            ..failure.clone()
        });
    }
    let err = check_cli_case(&failure_case, &title_mismatch)
        .expect_err("a CLI failure title divergence must be rejected");
    assert!(
        err.contains("CLI failure divergence") || err.contains("rb vm reported"),
        "{err}"
    );

    let mut refused_runtime_failure = observed.clone();
    refused_runtime_failure.compile = Err(failure.clone());
    assert!(
        check_cli_case(&failure_case, &refused_runtime_failure).is_err(),
        "a runtime-failure case refused at compile time must be rejected"
    );

    let output_case = curated(Category::ControlFlow, "cli_guard_output", "say 2\n", &["2"]);
    let ok = CliOutcome {
        stdout: vec!["2".to_string()],
        result: Ok(()),
    };
    let output_observed = CliCaseObservation {
        run: ok.clone(),
        interpreter: ok.clone(),
        compile: Ok(()),
        vm: Some(ok),
    };
    assert!(check_cli_case(&output_case, &output_observed).is_ok());

    let mut stdout_mismatch = output_observed.clone();
    if let Some(vm_outcome) = &mut stdout_mismatch.vm {
        vm_outcome.stdout = vec!["3".to_string()];
    }
    let err = check_cli_case(&output_case, &stdout_mismatch)
        .expect_err("a CLI stdout divergence must be rejected");
    assert!(err.contains("CLI stdout divergence"), "{err}");
}

fn print_then_fail_cli_case() -> Case {
    curated_err_with_output(
        Category::Errors,
        "cli_guard_print_then_fail",
        "say \"before\"\nsay 1 / 0\n",
        "RuntimeError",
        Some("Division by zero"),
        &["before"],
        (2, 1),
    )
}

fn print_then_fail_cli_observed(stdout: &[&str]) -> CliCaseObservation {
    let run_failure = CliFailure {
        title: "RuntimeError: Division by zero".to_string(),
        line: Some(2),
        column: Some(1),
        column_exact: false,
    };
    let interpreter_failure = CliFailure {
        column_exact: true,
        ..run_failure.clone()
    };
    let vm_failure = CliFailure {
        column_exact: false,
        ..run_failure.clone()
    };
    let run = CliOutcome {
        stdout: lines(stdout),
        result: Err(run_failure),
    };
    let interpreter = CliOutcome {
        stdout: lines(stdout),
        result: Err(interpreter_failure),
    };
    let vm = CliOutcome {
        stdout: lines(stdout),
        result: Err(vm_failure),
    };
    CliCaseObservation {
        run,
        interpreter,
        compile: Ok(()),
        vm: Some(vm),
    }
}

#[test]
fn cli_curated_print_then_fail_case_expects_prefailure_output() {
    let case = print_then_fail_cli_case();
    match &case.expected {
        Expected::Failure {
            output, cli_output, ..
        } => {
            assert_eq!(output, &lines(&["before"]));
            assert_eq!(cli_output, &lines(&["before"]));
        }
        other => panic!("expected a failure case, got {other:?}"),
    }
    let observed = print_then_fail_cli_observed(&["before"]);
    assert!(
        check_cli_case(&case, &observed).is_ok(),
        "both engines flushing the pre-failure line must be accepted"
    );
}

#[test]
fn edge_print_then_fail_cli_output_mismatch_is_rejected() {
    let case = print_then_fail_cli_case();
    let missing = print_then_fail_cli_observed(&[]);
    let err =
        check_cli_case(&case, &missing).expect_err("missing pre-failure stdout must be rejected");
    assert!(err.contains("before failing"), "{err}");

    let extra = print_then_fail_cli_observed(&["before", "after"]);
    let err =
        check_cli_case(&case, &extra).expect_err("extra stdout after the failure must be rejected");
    assert!(err.contains("before failing"), "{err}");
}

#[test]
fn print_then_fail_engines_must_agree_on_flushed_output() {
    let case = print_then_fail_cli_case();
    let scratch = Scratch::new("cli-print-then-fail");
    let observed = scratch.observe(&case);
    assert_eq!(
        observed.run.stdout,
        lines(&["before"]),
        "rb run must flush the pre-failure line"
    );
    let vm_outcome = observed
        .vm
        .as_ref()
        .expect("rb compile should produce a chunk for the print-then-fail case");
    assert_eq!(
        vm_outcome.stdout,
        lines(&["before"]),
        "rb vm must flush the pre-failure line"
    );
    check_cli_case(&case, &observed)
        .unwrap_or_else(|reason| panic!("real engines must agree on flushed output: {reason}"));

    let mut dropped_vm = observed.clone();
    if let Some(vm) = &mut dropped_vm.vm {
        vm.stdout = Vec::new();
    }
    assert!(
        check_cli_case(&case, &dropped_vm).is_err(),
        "a run/vm flushed-output divergence must be rejected"
    );

    let mut dropped_run = observed;
    dropped_run.run.stdout = Vec::new();
    assert!(
        check_cli_case(&case, &dropped_run).is_err(),
        "a run that drops its pre-failure output must be rejected"
    );
}
