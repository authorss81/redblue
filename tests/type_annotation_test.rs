//! The gradual type annotations `docs/GRAMMAR.md` and `SPEC.md` document: the
//! optional `: <type>` a binding, a constant, a parameter, a field or a return
//! may carry, the vocabulary the parser reads, and the declarations that are
//! still Not Implemented.
//!
//! The type system has two halves and the documents have to tell them apart:
//!
//! 1. the colon annotation over the small vocabulary (`number`, `text`,
//!    `yes/no`, `nothing`, `anything`, `A or B`, `list of <type>`,
//!    `name of <type>`) parses and the analyzer checks a contradiction it can
//!    see as a spanned `AnalyzerError`; a bare declaration and a program with no
//!    annotations keep the dynamic behaviour they always had;
//! 2. `record of`, `object`, `function`, `needs`/`gives`, the `as` spelling and
//!    the `identifier of type` parameter spelling are still refused, and §2.1 /
//!    §4.5 / §4.6 carry the notes that say so. The generic instantiation is
//!    covered by `tests/generic_type_annotation_test.rs`.
//!
//! This file runs both halves: the annotations that now work, the malformed
//! and doubled annotations that must still be refused with a readable
//! position, the examples SPEC.md still files under Not Implemented, and the
//! documentation markers themselves so a future phase cannot let either half
//! drift silently.

use redblue::lexer::Lexer;
use redblue::Error;

const GRAMMAR: &str = include_str!("../docs/GRAMMAR.md");
const SPEC: &str = include_str!("../SPEC.md");

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Runs a program through the whole front end — lex, parse, analyze — and
/// returns the failure, or `None` when the program got all the way through the
/// front end and would have run.
fn refused(source: &str) -> Option<Error> {
    let tokens = match Lexer::tokenize(source) {
        Ok(tokens) => tokens,
        Err(error) => return Some(error),
    };
    let ast = match redblue::parser::parse(tokens) {
        Ok(ast) => ast,
        Err(error) => return Some(error),
    };
    redblue::analyzer::analyze(&ast).err()
}

/// The failure `source` produced, or a panic explaining that it produced none.
fn expect_refusal(source: &str, what: &str) -> Error {
    refused(source).unwrap_or_else(|| {
        panic!(
            "{} is accepted by the front end today:\n{}\nEither the form is \
             implemented and the test has to pin its new behaviour, or the \
             rejection has been lost.",
            what, source
        )
    })
}

/// Runs a program through the whole pipeline and returns what it printed.
fn run(source: &str) -> Vec<String> {
    let tokens = Lexer::tokenize(source).expect("the program should lex");
    let ast = redblue::parser::parse(tokens).expect("the program should parse");
    redblue::analyzer::analyze(&ast).expect("the program should analyze");
    let (mut vm, result) = redblue::run_isolated(&ast);
    result.expect("the program should run");
    vm.take_output()
}

// ---------------------------------------------------------------------------
// The five implemented annotation hosts
// ---------------------------------------------------------------------------

/// One construct that the grammar spells with an optional type annotation.
///
/// * `bare` — the same construct with the annotation left out, which must run.
/// * `printed` — what both `bare` and `annotated` print.
/// * `annotated` — the implemented annotation form, which must run and print
///   the same thing.
/// * `malformed` / `doubled` — the annotation present with nothing after the
///   colon, and written twice. Both must be refused with a position.
struct Host {
    name: &'static str,
    bare: &'static str,
    printed: &'static [&'static str],
    annotated: &'static str,
    malformed: &'static str,
    doubled: &'static str,
}

const HOSTS: &[Host] = &[
    Host {
        name: "`set`",
        bare: "set x to 1\nsay x\n",
        printed: &["1"],
        annotated: "set x : number to 1\nsay x\n",
        malformed: "set x : to 1\nsay x\n",
        doubled: "set x : number : text to 1\nsay x\n",
    },
    Host {
        name: "`constant`",
        bare: "constant C to 1\nsay C\n",
        printed: &["1"],
        annotated: "constant C : number to 1\nsay C\n",
        malformed: "constant C : to 1\nsay C\n",
        doubled: "constant C : number : text to 1\nsay C\n",
    },
    Host {
        name: "`parameter`",
        bare: "to f(x)\n    give back x * 2\nend\nsay f(3)\n",
        printed: &["6"],
        annotated: "to f(x : number)\n    give back x * 2\nend\nsay f(3)\n",
        malformed: "to f(x :)\n    give back x * 2\nend\n",
        doubled: "to f(x : number : text)\n    give back x * 2\nend\n",
    },
    Host {
        name: "`has`",
        bare: "object P\n    has x\nend\nset P.x to 7\nsay P.x\n",
        printed: &["7"],
        annotated: "object P\n    has x : number\nend\nset P.x to 7\nsay P.x\n",
        malformed: "object P\n    has x :\nend\nsay P.x\n",
        doubled: "object P\n    has x : number : text\nend\nsay P.x\n",
    },
    Host {
        name: "function declaration",
        bare: "to f(a)\n    give back a + 1\nend\nsay f(1)\n",
        printed: &["2"],
        annotated: "to f(a : number) : number\n    give back a + 1\nend\nsay f(1)\n",
        malformed: "to f(a) :\n    give back a + 1\nend\nsay f(1)\n",
        doubled: "to f(a) : number : text\n    give back a + 1\nend\nsay f(1)\n",
    },
];

/// The lines of `docs/GRAMMAR.md`.
fn grammar_lines() -> Vec<&'static str> {
    GRAMMAR.lines().collect()
}

/// Whether the grammar line at `index` carries a **Not implemented** note in the
/// shape §4.3 established: a run of `//` comments immediately above it.
fn note_governs(lines: &[&str], index: usize) -> bool {
    let mut at = match index.checked_sub(1) {
        Some(at) => at,
        None => return false,
    };
    while lines[at].trim().is_empty() {
        at = match at.checked_sub(1) {
            Some(at) => at,
            None => return false,
        };
    }
    if !lines[at].trim_start().starts_with("//") {
        return false;
    }
    let mut note = String::new();
    loop {
        if !lines[at].trim_start().starts_with("//") {
            break;
        }
        note.insert_str(0, lines[at]);
        if at == 0 {
            break;
        }
        at -= 1;
    }
    note.to_lowercase().contains("not implemented")
}

/// The note, the `//` comments immediately above `index`, plus the Markdown
/// prose in the section it sits in. Fenced code lines are excluded so a word
/// does not satisfy itself.
fn note_text(lines: &[&str], index: usize) -> String {
    let mut text = String::new();
    let mut fenced = false;
    for at in section_bounds(lines, index) {
        if lines[at].trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        text.push_str(lines[at]);
        text.push('\n');
    }
    if let Some(comment) = comment_run(lines, index) {
        text.push_str(&comment);
    }
    text
}

/// The lines of the Markdown section `index` is in.
fn section_bounds(lines: &[&str], index: usize) -> std::ops::Range<usize> {
    let start = (0..=index)
        .rev()
        .find(|at| lines[*at].starts_with('#'))
        .unwrap_or(0);
    let end = ((index + 1)..lines.len())
        .find(|at| lines[*at].starts_with('#'))
        .unwrap_or(lines.len());
    start..end
}

/// The run of `//` comment lines immediately above `index`, or `None` when there
/// is not one.
fn comment_run(lines: &[&str], index: usize) -> Option<String> {
    let mut at = index.checked_sub(1)?;
    while lines[at].trim().is_empty() {
        at = at.checked_sub(1)?;
    }
    if !lines[at].trim_start().starts_with("//") {
        return None;
    }
    let mut note = String::new();
    loop {
        if !lines[at].trim_start().starts_with("//") {
            break;
        }
        note.insert_str(0, lines[at]);
        if at == 0 {
            break;
        }
        at -= 1;
    }
    Some(note)
}

/// The index of the first grammar line containing `anchor`.
fn grammar_line(anchor: &str) -> usize {
    grammar_lines()
        .iter()
        .position(|line| line.contains(anchor))
        .unwrap_or_else(|| panic!("docs/GRAMMAR.md must keep the production `{}`", anchor))
}

// ---------------------------------------------------------------------------
// 1. Implemented annotations run; malformed and doubled ones are refused
// ---------------------------------------------------------------------------

/// Each implemented annotation parses, analyzes and prints the same value as
/// the bare declaration it annotates.
#[test]
fn every_implemented_type_annotation_is_accepted_and_runs() {
    for host in HOSTS {
        let expected: Vec<String> = host.printed.iter().map(|s| s.to_string()).collect();
        assert_eq!(
            run(host.annotated),
            expected,
            "{} with its implemented annotation must run and print the same value as the bare form",
            host.name
        );
    }
}

/// The annotation present, absent, malformed and doubled on each of the five
/// hosts: absent and present run; malformed and doubled are refused with a
/// message and a position.
#[test]
fn edge_annotation_absent_present_malformed_and_doubled_on_all_five_hosts() {
    for host in HOSTS {
        let expected: Vec<String> = host.printed.iter().map(|s| s.to_string()).collect();
        assert_eq!(
            run(host.bare),
            expected,
            "{} without an annotation must still run",
            host.name
        );
        assert!(
            refused(host.annotated).is_none(),
            "{} with a well-formed annotation must be accepted, got: {:?}",
            host.name,
            refused(host.annotated).map(|e| e.to_string())
        );

        for (state, source) in [("malformed", host.malformed), ("doubled", host.doubled)] {
            let error = expect_refusal(source, &format!("a {} annotation on {}", state, host.name));
            assert!(
                error.span().is_some(),
                "a {} annotation on {} must be refused with a position, got: {}",
                state,
                host.name,
                error
            );
            assert!(
                !error.to_string().is_empty(),
                "a {} annotation on {} must be refused with a message",
                state,
                host.name
            );
        }
    }
}

/// The forms still marked Not Implemented really are refused by the front end.
#[test]
fn every_unimplemented_type_declaration_is_still_refused() {
    for (source, what) in [
        (
            "to f(a)\n    needs number\n    give back a\nend\n",
            "`needs`",
        ),
        (
            "to f(a)\n    gives number\n    give back a\nend\n",
            "`gives`",
        ),
        (
            "to f(x of number)\n    give back x\nend\n",
            "`of` parameter",
        ),
        ("set numbers to list of number\n", "`list of` declaration"),
        (
            "set Point to record { x: number, y: number }\n",
            "`record` declaration",
        ),
        ("set Person to object\n", "`object` declaration"),
        (
            "set x : record of { x: number } to 1\n",
            "record type annotation",
        ),
        (
            "set x : record of number to 1\n",
            "record type annotation without fields",
        ),
        ("set x : object to 1\n", "object type annotation"),
        (
            "set x : function to number to 1\n",
            "function type annotation",
        ),
        (
            "set x : function of number to 1\n",
            "function type annotation with `of`",
        ),
        ("set x : banana to 1\n", "unknown type name"),
        ("set x to 10 as number\n", "`as` annotation spelling"),
    ] {
        let error = expect_refusal(source, what);
        assert!(
            error.span().is_some(),
            "the refusal of {} must carry a position, got: {}",
            what,
            error
        );
        assert!(
            !error.to_string().is_empty(),
            "the refusal of {} must carry a message",
            what
        );
    }
}

/// `needs` is a contract clause now, so `needs number` is refused for the
/// unknown condition name `number`; `gives` and `list` remain ordinary
/// identifiers the analyzer names. All three stay usable as binding names, and
/// the type words `number`, `text`, `list`, `record`, `anything` remain usable
/// as ordinary binding names as well.
#[test]
fn edge_needs_gives_and_list_of_are_ordinary_identifiers_the_analyzer_names() {
    for (source, named) in [
        (
            "to f(a)\n    needs number\n    give back a\nend\n",
            "number",
        ),
        ("to f(a)\n    gives number\n    give back a\nend\n", "gives"),
        ("set numbers to list of number\n", "list"),
    ] {
        let error = expect_refusal(source, &format!("`{}`", source.trim()));
        let rendered = error.to_string();

        assert!(
            rendered.contains(&format!("Unknown variable '{}'", named)),
            "`{}` must be refused by naming `{}` as the unknown name, got: {}",
            source.trim(),
            named,
            rendered
        );
        assert!(
            error.span().is_some(),
            "the refusal of `{}` must carry a position",
            source.trim()
        );
    }

    for (word, printed) in [
        ("needs", "1"),
        ("gives", "2"),
        ("list", "3"),
        ("record", "4"),
        ("number", "5"),
        ("text", "6"),
        ("anything", "7"),
    ] {
        let source = format!("set {} to {}\nsay {}\n", word, printed, word);
        assert_eq!(
            run(&source),
            vec![printed.to_string()],
            "`{}` is not a keyword, so binding and reading it must work as a name",
            word
        );
    }
}

/// A malformed annotation or an unknown type name is reported at the offending
/// token with a message that names the word the writer wrote, never a raw
/// `TokenKind`.
#[test]
fn the_rejection_of_a_malformed_or_unknown_annotation_names_what_it_wanted() {
    for (source, message, (line, column)) in [
        ("set x : to 1\n", "Expected a type after ':'", (1, 9)),
        ("constant C : to 1\n", "Expected a type after ':'", (1, 14)),
        ("set x : banana to 1\n", "Expected a type after ':'", (1, 9)),
        ("set x : list to 1\n", "Expected 'of' after 'list'", (1, 14)),
        ("set x : yes to 1\n", "Expected '/no' after 'yes'", (1, 13)),
        (
            "to add(a as number)\n    give back a\nend\n",
            "Expected RightParen but got 'as'",
            (1, 10),
        ),
    ] {
        let error = expect_refusal(source, &format!("the annotation in {:?}", source.trim()));
        let rendered = error.to_string();

        assert!(
            rendered.contains(message),
            "the rejection of `{}` must contain `{}`, got: {}",
            source.trim(),
            message,
            rendered
        );
        assert!(
            !rendered.contains("TokenKind::"),
            "the rejection of `{}` names an internal type instead of the word: {}",
            source.trim(),
            rendered
        );

        let span = error.span().expect("a refusal with a position");
        assert_eq!(
            (span.line, span.column),
            (line, column),
            "the rejection of `{}` must point at the offending token",
            source.trim()
        );
    }
}

// ---------------------------------------------------------------------------
// 2. The documentation marks what is still unimplemented
// ---------------------------------------------------------------------------

/// The richer type productions still carry their Not Implemented notes.
#[test]
fn every_unimplemented_type_declaration_is_marked_not_implemented() {
    let lines = grammar_lines();
    for anchor in [
        "record_type      =",
        "type_field       =",
        "object_type      =",
        "function_type    =",
    ] {
        let index = grammar_line(anchor);
        assert!(
            note_governs(&lines, index),
            "docs/GRAMMAR.md's `{}` production is still Not Implemented and must keep its note",
            anchor.trim_end()
        );
    }
}

/// The implemented type-expression productions do not carry a blanket Not
/// Implemented note: only the record/object/function/generic block does.
#[test]
fn every_implemented_type_expression_carries_no_not_implemented_note() {
    let lines = grammar_lines();
    for anchor in [
        "type_expression  =",
        "union_type       =",
        "primitive_type   =",
        "list_type        =",
        "generic_type     =",
    ] {
        let index = grammar_line(anchor);
        assert!(
            !note_governs(&lines, index),
            "docs/GRAMMAR.md's `{}` production is implemented and must not be marked Not Implemented",
            anchor.trim_end()
        );
    }
}

/// Every keyword literal in a marked production is either reserved in §1.3 or
/// named by the note that marks its production.
#[test]
fn every_word_a_marked_production_spells_as_a_literal_is_reserved_or_named_in_its_note() {
    let lines = grammar_lines();
    let reserved = grammar_keywords();

    let mut regions: Vec<(usize, bool)> = vec![
        (grammar_line("record_type      ="), false),
        (grammar_line("type_field       ="), false),
        (grammar_line("object_type      ="), false),
        (grammar_line("function_type    ="), false),
        (grammar_line("function_decl    ="), false),
        (grammar_line("parameter        ="), false),
    ];

    let unmarked: Vec<&str> = regions
        .iter()
        .filter(|(index, _)| !note_governs(&lines, *index))
        .map(|_| "one of the still-unimplemented productions")
        .collect();
    assert!(
        unmarked.is_empty(),
        "the scan only covers marked productions, and {} of them carry no note",
        unmarked.len()
    );

    regions.sort_by_key(|(index, _)| *index);
    let unnamed = unmarked_literal_words(&lines, &reserved, &regions);

    assert!(
        unnamed.is_empty(),
        "docs/GRAMMAR.md spells {} word(s) as keywords in a still-unimplemented production \
         without marking them either reserved or named by its note: {}",
        unnamed.len(),
        unnamed.join(", ")
    );

    for word in ["needs", "gives", "default", "list", "record", "function"] {
        assert!(
            !Lexer::keywords().contains(&word),
            "`{}` is reserved by the lexer; if the parser now reads it, drop the Not-implemented \
             note it is listed under with the same change",
            word
        );
    }
}

/// The drift check catches a stray literal in a marked production.
#[test]
fn edge_an_unnamed_literal_in_a_marked_production_is_reported() {
    let lines = vec![
        "### 9.9 Synthetic",
        "",
        "```",
        "// NOT IMPLEMENTED. `needs` is an ordinary identifier, not a keyword.",
        "synthetic_decl   = 'needs' 'bogusword'",
        "```",
        "",
    ];
    let index = lines
        .iter()
        .position(|line| line.contains("synthetic_decl"))
        .expect("the synthetic production must be present");
    let reserved: Vec<String> = Vec::new();

    let unnamed = unmarked_literal_words(&lines, &reserved, &[(index, false)]);

    assert!(
        unnamed.iter().any(|entry| entry.contains("bogusword")),
        "an unmarked literal must be reported, got: {:?}",
        unnamed
    );
    assert!(
        !unnamed.iter().any(|entry| entry.contains("needs")),
        "a literal named in the note must not be reported, got: {:?}",
        unnamed
    );
}

/// The words `docs/GRAMMAR.md` §1.3 lists, read out of the fenced table.
fn grammar_keywords() -> Vec<String> {
    let section = GRAMMAR
        .split("### 1.3 Keywords (Reserved)")
        .nth(1)
        .and_then(|rest| rest.split("```").nth(1))
        .expect("GRAMMAR.md must keep a fenced keyword table under §1.3");

    section
        .split('\'')
        .skip(1)
        .step_by(2)
        .filter(|word| !word.contains(' '))
        .map(|word| word.to_string())
        .collect()
}

/// The lines a note at `index` governs: the note's own run, the production, and
/// its continuation lines up to the blank line that ends it.
fn marked_region(lines: &[&str], index: usize, whole_block: bool) -> Vec<usize> {
    if whole_block {
        let mut start = index;
        while start > 0 && !lines[start].trim_start().starts_with("//") {
            start -= 1;
        }
        let mut end = start;
        while end < lines.len() && lines[end].trim() != "```" {
            end += 1;
        }
        return (start..end).collect();
    }

    let mut start = index;
    while start > 0 && lines[start - 1].trim_start().starts_with("//") {
        start -= 1;
    }
    let mut end = index;
    while end < lines.len() && !lines[end].trim().is_empty() {
        end += 1;
    }
    (start..end).collect()
}

/// The words every marked production in `regions` spells as a literal that is
/// neither reserved in §1.3 nor named by the note that marks it. Empty means
/// the documents keep their promise.
fn unmarked_literal_words(
    lines: &[&str],
    reserved: &[String],
    regions: &[(usize, bool)],
) -> Vec<String> {
    let mut unnamed = Vec::new();
    for &(index, whole_block) in regions {
        let note = note_text(lines, index);
        for at in marked_region(lines, index, whole_block) {
            for word in literals(lines[at]) {
                if reserved.contains(&word) || contains_word(&note, &word) {
                    continue;
                }
                unnamed.push(format!("'{}' on line {}", word, at + 1));
            }
        }
    }
    unnamed
}

/// The words a grammar line spells as a single-quoted literal.
fn literals(line: &str) -> Vec<String> {
    line.split('\'')
        .skip(1)
        .step_by(2)
        .flat_map(|literal| literal.split([' ', '/']))
        .filter(|word| word.len() > 1 && word.chars().all(|c| c.is_ascii_lowercase()))
        .map(|word| word.to_string())
        .collect()
}

/// Whether `text` names `word` as a whole word.
fn contains_word(text: &str, word: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|piece| piece == word)
}

// ---------------------------------------------------------------------------
// 3. SPEC.md documents both halves
// ---------------------------------------------------------------------------

#[test]
fn every_spec_section_that_still_shows_unimplemented_type_syntax_says_so() {
    for heading in ["### Complex Types", "### Type Inference"] {
        let section = section_containing(SPEC, heading);
        assert!(
            section.to_lowercase().contains("not implemented"),
            "SPEC.md `{}` still shows unimplemented type syntax with no Not-implemented note",
            heading
        );
    }

    let explicit = section_containing(SPEC, "### Explicit Types");
    assert!(
        explicit.to_lowercase().contains("still not implemented")
            && explicit.contains("colon spelling")
            && explicit.contains("is implemented"),
        "SPEC.md `### Explicit Types` must say the `as` spelling is still unimplemented and the \
         colon spelling is implemented"
    );
    let annotations = section_containing(SPEC, "### Type Annotations");
    assert!(
        annotations.contains("is implemented") && annotations.contains("still refused"),
        "SPEC.md `### Type Annotations` must say the colon annotations are implemented and the \
         `as` spelling is still refused"
    );

    for (name, document) in [("SPEC.md", SPEC), ("docs/GRAMMAR.md", GRAMMAR)] {
        for promise in [
            "set numbers to list of number",
            "record { x: number",
            "needs number",
            "a as number",
            "as number",
        ] {
            for section in sections_mentioning(document, promise) {
                let lower = section.to_lowercase();
                assert!(
                    lower.contains("not implemented") || lower.contains("refused"),
                    "{} writes still-unimplemented `{}` in `{}`, which does not say the form is \
                     not implemented or refused",
                    name,
                    promise,
                    heading_of(&section)
                );
            }
        }
    }
}

/// The "Complex Types" section names the exact refusal each example produces,
/// and the column of its refusal.
#[test]
fn edge_the_complex_type_examples_are_refused_exactly_as_spec_says() {
    for (source, message, column) in [
        (
            "set numbers to list of number\n",
            "Unknown variable 'list'",
            16,
        ),
        ("set names to list of text\n", "Unknown variable 'list'", 14),
        (
            "set Point to record { x: number, y: number }\n",
            "Unknown variable 'record'",
            14,
        ),
        ("set Person to object\n", "Unexpected token 'object'", 15),
    ] {
        let error = expect_refusal(
            source,
            &format!("the documented example {:?}", source.trim()),
        );
        assert!(
            error.to_string().contains(message),
            "the documented example `{}` must fail with `{}`, got: {}",
            source.trim(),
            message,
            error
        );
        assert_eq!(
            error.span().map(|span| span.column),
            Some(column),
            "the documented example `{}` must be refused at the column this test pins",
            source.trim()
        );
    }
}

// ---------------------------------------------------------------------------
// 4. The bare forms still work; positions and edge cases
// ---------------------------------------------------------------------------

/// The declarations that carry an optional annotation still parse without it.
#[test]
fn edge_the_bare_form_of_every_annotated_declaration_still_runs() {
    for host in HOSTS {
        let printed = run(host.bare);
        let expected: Vec<String> = host.printed.iter().map(|s| s.to_string()).collect();
        assert_eq!(
            printed, expected,
            "{} without its annotation printed the wrong thing",
            host.name
        );
    }
}

/// The malformed annotation is a failure the caller receives, not a panic and
/// not an accepted declaration.
#[test]
fn edge_a_malformed_annotation_returns_an_error_rather_than_panicking() {
    let tokens = Lexer::tokenize("set x : to 1\n").expect("the source should lex");
    let parsed = redblue::parser::parse(tokens);

    assert!(
        parsed.is_err(),
        "a malformed annotation must be refused, not accepted: {:?}",
        parsed.map(|_| "accepted")
    );
    let error = parsed.unwrap_err();
    assert!(error.to_string().contains("Expected a type after ':'"));
    assert_eq!(
        error.span().map(|span| (span.line, span.column)),
        Some((1, 9))
    );
}

/// CRLF line endings keep both halves: a well-formed annotation runs, and a
/// malformed one is still refused at line one.
#[test]
fn edge_annotations_work_with_crlf_line_endings() {
    assert_eq!(
        run("set x : number to 1\r\nsay x\r\n"),
        vec!["1"],
        "a well-formed annotation with CRLF endings must run"
    );

    let error = expect_refusal("set x : to 1\r\nsay x\r\n", "a malformed CRLF annotation");
    assert!(
        error.to_string().contains("Expected a type after ':'"),
        "the CRLF refusal must name the missing type, got: {}",
        error
    );
    assert_eq!(error.span().map(|span| span.line), Some(1));
}

/// A Unicode identifier is still an identifier, so annotating it runs and a
/// contradiction points at its colon.
#[test]
fn edge_annotation_on_a_unicode_identifier_is_checked() {
    assert_eq!(
        run("set café : number to 1\nsay café\n"),
        vec!["1"],
        "a Unicode name's annotation must run when it is consistent"
    );

    let error = expect_refusal(
        "set café : number to \"non\"\nsay café\n",
        "a Unicode name's contradiction",
    );
    assert_eq!(error.span().map(|span| span.column), Some(10));
    assert!(
        error.to_string().contains("number") && error.to_string().contains("text"),
        "a Unicode name's contradiction must name both types, got: {}",
        error
    );
}

/// With no annotation there is nothing to enforce, so a bare name is free to
/// hold a number, then text, then a boolean, then nothing.
#[test]
fn edge_a_bare_name_is_not_type_checked_across_runtime_types() {
    let printed = run("set x to 1\nsay x\n\
         set x to \"text\"\nsay x\n\
         set x to yes\nsay x\n\
         set x to nothing\nsay x\n");

    assert_eq!(
        printed,
        vec!["1", "text", "yes", "nothing"],
        "a bare name must keep holding whatever value it is given, because no \
         type annotation is implemented"
    );
}

/// A contradiction on a later line is reported at that annotation's line and
/// column, not at the first line of the program.
#[test]
fn edge_an_annotation_on_a_later_line_reports_its_own_line() {
    for (source, (line, column)) in [
        ("\nsay \"a\"\n\nset x : number to \"bad\"\n", (4, 7)),
        (
            "to f(a)\n    give back a\nend\n\nconstant C : text to 1\n",
            (5, 12),
        ),
        (
            "object P\n    has x\n    has y : number default \"no\"\nend\n",
            (3, 11),
        ),
    ] {
        let error = expect_refusal(source, "an annotation contradiction on a later line");
        let span = error.span().expect("the rejection must carry a position");
        assert_eq!(
            (span.line, span.column),
            (line, column),
            "the rejection of `{}` must point at the annotation, got: {}",
            source.trim(),
            error
        );
    }
}

/// A well-formed `constant` annotation parses; a contradiction against it is
/// the analyzer's `Error::Analyzer`, carrying the annotation's position.
#[test]
fn edge_a_constant_annotation_returns_an_error() {
    let tokens = Lexer::tokenize("constant C : text to 1\n").expect("the source should lex");
    let ast = redblue::parser::parse(tokens).expect("a well-formed annotation should parse");
    let error = redblue::analyzer::analyze(&ast)
        .expect_err("a text constant declared with a number must be refused");

    assert!(
        matches!(error, Error::Analyzer(_, _)),
        "a contradiction against a constant annotation is an analyzer error, got: {}",
        error
    );
    assert_eq!(error.span().map(|span| span.column), Some(12));
    assert!(
        error.to_string().contains("text") && error.to_string().contains("number"),
        "the constant's contradiction must name both types, got: {}",
        error
    );
}

// ---------------------------------------------------------------------------
// Section helpers
// ---------------------------------------------------------------------------

/// Every section of a Markdown document: the text from one heading to the next.
fn sections_of(document: &str) -> Vec<String> {
    let mut sections = Vec::new();
    let mut current = String::new();

    for line in document.lines() {
        if line.starts_with('#') {
            sections.push(std::mem::take(&mut current));
        }
        current.push_str(line);
        current.push('\n');
    }
    sections.push(current);
    sections
}

/// The sections of `document` that write the type form `promise` as a whole
/// form: an occurrence whose last word does not run on into a longer word.
fn sections_mentioning(document: &str, promise: &str) -> Vec<String> {
    sections_of(document)
        .into_iter()
        .filter(|section| {
            section.match_indices(promise).any(|(at, _)| {
                section[at + promise.len()..]
                    .chars()
                    .next()
                    .map(|next| !next.is_alphanumeric() && next != '_')
                    .unwrap_or(true)
            })
        })
        .collect()
}

/// The section of `document` whose first heading line is `heading`.
fn section_containing(document: &str, heading: &str) -> String {
    sections_of(document)
        .into_iter()
        .find(|section| section.lines().next().map(|l| l.trim()) == Some(heading))
        .unwrap_or_else(|| panic!("the document must keep a `{}` section", heading))
}

/// The heading line of a section, for a message that has to say where it looked.
fn heading_of(section: &str) -> &str {
    section
        .lines()
        .find(|line| line.starts_with('#'))
        .unwrap_or("<no heading>")
}
