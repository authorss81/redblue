//! Every word the lexer reserves must be a word the parser can read.
//!
//! The lexer's keyword table and the parser's `match` arms are two halves of one
//! contract, and nothing in either file checked the other. Nine words sat in the
//! table with no arm anywhere in `src/parser.rs` to match them, so the lexer
//! produced a token the parser could not consume: the program died with
//! `ParserError: Unexpected token Async`, naming an internal `TokenKind` variant
//! the reader has never seen, and the word could not be used as an ordinary
//! identifier either (`set async to 1` died the same way).
//!
//! The first test here is the enumeration that would have caught it. It reads
//! `src/parser.rs` as text and requires a `TokenKind::<Kind>` arm for every
//! keyword the lexer reserves, so adding a word to `KEYWORDS` without giving the
//! parser a rule for it fails this test rather than shipping.

use redblue::lexer::{Lexer, TokenKind, KEYWORDS};
use redblue::Error;

const PARSER_SOURCE: &str = include_str!("../src/parser.rs");
const SPEC: &str = include_str!("../SPEC.md");
const GRAMMAR: &str = include_str!("../docs/GRAMMAR.md");

/// The two-word forms the table spells as one keyword.
const TWO_WORD: &[&str] = &["give back", "might fail"];

/// The words this phase freed: the lexer reserved them and no parser arm read
/// them, so they are identifiers again.
const FREED: &[&str] = &[
    "are", "ask", "async", "done", "new", "parallel", "that", "wait", "when",
];

/// The kind name as written in the `TokenKind` enum, without the payload a
/// `Debug` print puts on a value-carrying variant: the parser writes
/// `TokenKind::YesNo(_)`, not `TokenKind::YesNo(true)`.
fn kind_name(kind: &TokenKind) -> String {
    let printed = format!("{:?}", kind);
    match printed.find('(') {
        Some(open) => printed[..open].to_string(),
        None => printed,
    }
}

/// Runs a program through the full pipeline and returns what it printed, or the
/// error it reported.
fn run(source: &str) -> Result<Vec<String>, Error> {
    let tokens = Lexer::tokenize(source)?;
    let ast = redblue::parser::parse(tokens)?;
    redblue::analyzer::analyze(&ast)?;
    let (mut vm, result) = redblue::run_isolated(&ast);
    result.map(|_| vm.take_output())
}

/// The parser's complaint about a token, or `None` when the token parsed.
fn parse_error(source: &str) -> Option<String> {
    Lexer::tokenize(source)
        .ok()
        .and_then(|tokens| redblue::parser::parse(tokens).err())
        .map(|error| error.to_string())
}

/// The message and position a parse failed at, or `None` when it parsed.
fn parse_failure(source: &str) -> Option<(String, (usize, usize))> {
    let error = Lexer::tokenize(source)
        .ok()
        .and_then(|tokens| redblue::parser::parse(tokens).err())?;

    let position = error.span().map(|span| (span.line, span.column));
    Some((
        error.to_string(),
        position.expect("a parser error carries a span"),
    ))
}

// ---------------------------------------------------------------------------
// The enumeration: no keyword without a parser arm
// ---------------------------------------------------------------------------

#[test]
fn every_reserved_keyword_has_a_parser_arm() {
    let mut orphans = Vec::new();

    for (word, kind) in KEYWORDS {
        // `YesNo(true)` and friends carry a payload; the arm is written as
        // `TokenKind::YesNo(_)`, which the bare name still matches.
        let arm = format!("TokenKind::{}", kind_name(kind));
        if !PARSER_SOURCE.contains(&arm) {
            orphans.push(format!("`{}` ({})", word, arm));
        }
    }

    assert!(
        orphans.is_empty(),
        "the lexer reserves {} word(s) no parser arm can read: {}. Either give the \
         parser a rule for them, or free the words so they lex as identifiers",
        orphans.len(),
        orphans.join(", ")
    );
}

/// One snippet per reserved word, each putting the word in the position its own
/// grammar gives it. The scan above proves a `TokenKind::<Kind>` string appears
/// somewhere in `src/parser.rs`, which is evidence about text, not about the
/// parser. This table is the behavioural half: every word below has to survive a
/// real `parse`, so a word that is reserved but unread shows up here as a
/// concrete error message instead of a silent string match.
const REACHABLE: &[(&str, &str)] = &[
    ("set", "set total to 1\n"),
    ("constant", "constant answer to 42\n"),
    ("to", "set total to 1\n"),
    ("is", "set same to 1 is 1\n"),
    ("if", "if 1 is 1 then\n    say \"a\"\nend\n"),
    ("then", "if 1 is 1 then\n    say \"a\"\nend\n"),
    (
        "else",
        "if 1 is 1 then\n    say \"a\"\nelse\n    say \"b\"\nend\n",
    ),
    ("end", "if 1 is 1 then\n    say \"a\"\nend\n"),
    ("unless", "unless 1 is 2 then\n    say \"a\"\nend\n"),
    ("for", "for each x in [1]\n    say x\nend\n"),
    ("each", "for each x in [1]\n    say x\nend\n"),
    ("in", "for each x in [1]\n    say x\nend\n"),
    ("from", "for each x from 1 to 2\n    say x\nend\n"),
    ("times", "repeat 3 times\n    say \"a\"\nend\n"),
    ("while", "while 1 is 2\n    say \"a\"\nend\n"),
    (
        "repeat",
        "repeat 3 times\n    say \"a\"\nend\n",
    ),
    // The row has to run as well as parse: a reserved word whose construct
    // parses but dies at run time is not reachable, and the reader only finds
    // out when they write the word themselves. `n` counts to three so `until`
    // terminates on the third turn instead of running to the loop guard.
    ("until", "set n to 0\nrepeat\n    set n to n + 1\nuntil n is 3\nsay n\n"),
    ("break", "for each x in [1]\n    break\nend\n"),
    ("skip", "for each x in [1]\n    skip\nend\n"),
    (
        "return",
        "to answer()\n    return 1\nend\n",
    ),
    ("give", "to answer()\n    give back 1\nend\n"),
    ("back", "to answer()\n    give back 1\nend\n"),
    (
        "might",
        "set data to might fail files.read(\"x\")\n",
    ),
    (
        "fail",
        "set data to might fail files.read(\"x\")\n",
    ),
    ("say", "say \"a\"\n"),
    ("print", "print \"a\"\n"),
    (
        "try",
        "try\n    say \"a\"\ncatch error\n    say \"b\"\nend\n",
    ),
    (
        "catch",
        "try\n    say \"a\"\ncatch error\n    say \"b\"\nend\n",
    ),
    (
        "finally",
        "try\n    say \"a\"\nfinally\n    say \"b\"\nend\n",
    ),
    ("and", "set both to 1 and 2\n"),
    ("or", "set either to 1 or 2\n"),
    ("not", "set negated to not 1\n"),
    ("mod", "set remainder to 5 mod 2\n"),
    ("nothing", "set empty to nothing\n"),
    ("module", "module Helpers\n    say \"a\"\nend\n"),
    ("import", "import files\n"),
    (
        "export",
        "module Helpers\n    to helper()\n        say \"a\"\n    end\n    export helper\nend\n",
    ),
    ("as", "import files as f\n"),
    ("test", "test \"a case\"\n    say \"a\"\nend\n"),
    (
        "expect",
        "test \"a case\"\n    expect 1 to be 1\nend\n",
    ),
    (
        "object",
        "object Counter\n    has count\nend\n",
    ),
    (
        "has",
        "object Counter\n    has count\nend\n",
    ),
    // A field is only in scope through `this`, so the `can` row writes it the
    // way the row above does; the two differ only in the word each is filed
    // under, and both spell the word they are filed under.
    (
        "can",
        "object Counter\n    has count\n    to can bump()\n        set this.count to this.count + 1\n    end\nend\n",
    ),
    (
        "this",
        "object Counter\n    has count\n    to can bump()\n        set this.count to this.count + 1\n    end\nend\n",
    ),
    // The parent has to exist in the same file, or the analyzer refuses the
    // declaration at run time with `Unknown parent object`.
    (
        "extends",
        "object Base\n    has n\nend\nobject Tally extends Base\n    has total\nend\n",
    ),
    // `yes` and `no` are reserved in their own right and have one kind between
    // them, so their row carries the literal the parser writes.
    ("yes", "set flag to yes\n"),
    ("no", "set flag to no\n"),
];

/// Whether `source` contains `word` as a whole word, which is what a row of
/// `REACHABLE` has to do: a snippet that never spells the word it is filed
/// under proves nothing about that word, and the row can go stale — or be
/// copied from its neighbour — without any test noticing.
fn contains_word(source: &str, word: &str) -> bool {
    source
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|piece| piece == word)
}

#[test]
fn edge_every_reserved_keyword_parses_in_the_position_its_grammar_gives_it() {
    let covered: std::collections::BTreeSet<&str> =
        REACHABLE.iter().map(|(word, _)| *word).collect();
    let missing: Vec<&str> = KEYWORDS
        .iter()
        .map(|(word, _)| *word)
        .filter(|word| !covered.contains(word))
        .collect();
    assert!(
        missing.is_empty(),
        "the reachability table does not cover every reserved word: {}. Add the word \
         with the snippet that exercises it, so no reserved word ships unproven",
        missing.join(", ")
    );

    for (word, source) in REACHABLE {
        // The row has to spell the word it is filed under. A snippet that never
        // writes it exercises whatever else it contains, and the word it is
        // meant to cover goes unproven.
        assert!(
            contains_word(source, word),
            "the reachability row for `{}` never writes that word, so it proves nothing \
             about it: {}",
            word,
            source
        );

        if let Some(message) = parse_error(source) {
            panic!(
                "`{}` is reserved but the parser cannot read it where it belongs: {}\n  in {}",
                word, message, source
            );
        }

        // And it has to run. A word whose construct parses and then dies at run
        // time is reserved-but-unreachable all the same, and the reader finds
        // out only by writing the word. `run` lexes, parses, analyzes and
        // executes in one go, so this is the whole pipeline, not a parse.
        if let Err(error) = run(source) {
            panic!(
                "`{}` is reserved and parses, but the program it builds does not run: {}\n  in {}",
                word, error, source
            );
        }
    }
}

#[test]
fn the_freed_words_lex_as_identifiers_and_run_as_names() {
    for word in FREED {
        assert!(
            !Lexer::keywords().contains(word),
            "`{}` is still reserved by the lexer",
            word
        );

        let source = format!("set {} to 1\nsay {}\n", word, word);
        let output = run(&source)
            .unwrap_or_else(|error| panic!("`{}` should be an ordinary name: {}", word, error));

        assert_eq!(
            output,
            vec!["1".to_string()],
            "`set {} to 1` then `say {}` printed the wrong thing",
            word,
            word
        );
    }
}

// ---------------------------------------------------------------------------
// Error messages name the word, not the token kind
// ---------------------------------------------------------------------------

/// Words the parser really does own: a rejection here is a correct one, and it
/// has to say which word it rejected. Each is one that reaches the expression
/// reader with no rule for it, which is the path that used to name a `TokenKind`.
const RESERVED: &[&str] = &[
    "and", "as", "can", "catch", "each", "else", "extends", "finally", "from", "has", "in", "or",
    "then", "times",
];

/// Words the parser owns and that can stand where a name is required.
const NAME_POSITION: &[&str] = &["if", "end", "say", "from", "each", "while"];

#[test]
fn a_rejected_keyword_names_the_word_not_the_token_kind() {
    for word in RESERVED {
        let message = parse_error(&format!("{} 1\n", word))
            .unwrap_or_else(|| panic!("`{}` should not start an expression", word));

        assert!(
            message.contains(word),
            "the rejection of `{}` does not name the word: {}",
            word,
            message
        );
        assert!(
            !message.contains("TokenKind::"),
            "the rejection of `{}` names an internal type instead of the word: {}",
            word,
            message
        );
    }
}

#[test]
fn a_reserved_word_as_a_variable_name_is_refused_by_name() {
    for word in NAME_POSITION {
        let message = parse_error(&format!("set {} to 1\n", word))
            .unwrap_or_else(|| panic!("`set {} to 1` should be refused", word));

        assert!(
            message.contains(word),
            "`set {} to 1` should name the offending word: {}",
            word,
            message
        );
    }
}

/// The exact text a reader sees, so the message cannot drift back to a
/// `TokenKind` name one edit away without this going red.
///
/// The finding this phase fixes was a rejection reading `Unexpected token Async`
/// — a name from inside the implementation, at a position the writer could not
/// act on. Both halves are pinned: the word, and the column that points at it.
/// `set if to 1` puts `if` at 1-based column 5.
#[test]
fn edge_the_rejection_of_a_reserved_word_names_the_word_at_its_column() {
    let (message, position) = parse_failure("set if to 1\n")
        .expect("`set if to 1` must be refused because `if` is a keyword");

    assert!(
        message.contains("Expected variable name, found reserved word 'if'"),
        "the rejection must name the word, got: {}",
        message
    );
    assert!(
        !message.contains("TokenKind::"),
        "the rejection names an internal type instead of the word: {}",
        message
    );
    assert_eq!(
        position,
        (1, 5),
        "the rejection must point at the offending word's column"
    );

    // The same holds for a word that reaches the expression reader with no rule
    // for it: `and` alone is a rejection, and it names `and`.
    let (message, position) =
        parse_failure("and 1\n").expect("a bare `and` is not an expression and must be refused");
    assert!(
        message.contains("Unexpected token 'and'"),
        "the rejection must name the word, got: {}",
        message
    );
    assert_eq!(position, (1, 1), "the rejection must point at column 1");
}

/// The name positions that ask for a name of their own rather than sharing the
/// generic one: an `object`'s own name, the name of the object it `extends`, and
/// a `test`'s name.
///
/// These three read their names by hand and were the last three sites still
/// reporting a bare `Expected object name` / `Expected parent object name` /
/// `Expected test name`, which names what was wanted and not what was found —
/// the reader is left looking for a missing word rather than at the reserved one
/// in front of them.
#[test]
fn edge_a_reserved_word_where_an_object_or_test_name_is_required_is_refused_by_name() {
    for (source, expected, position) in [
        (
            "object if\n    has a\nend\n",
            "Expected object name, found reserved word 'if'",
            (1, 8),
        ),
        (
            "object Base\n    has a\nend\nobject Child extends end\n",
            "Expected parent object name, found reserved word 'end'",
            (4, 22),
        ),
        (
            "test end\n    say \"a\"\nend\n",
            "Expected test name, found reserved word 'end'",
            (1, 6),
        ),
    ] {
        let (message, at) =
            parse_failure(source).unwrap_or_else(|| panic!("`{}` must be refused", source.trim()));

        assert!(
            message.contains(expected),
            "the rejection of `{}` must read `{}`, got: {}",
            source.trim(),
            expected,
            message
        );
        assert!(
            !message.contains("TokenKind::"),
            "the rejection names an internal type instead of the word: {}",
            message
        );
        assert_eq!(
            at, position,
            "the rejection must point at the offending word's column"
        );
    }
}

// ---------------------------------------------------------------------------
// Edge cases: the four positions a reserved word shows up in
// ---------------------------------------------------------------------------

#[test]
fn edge_reserved_word_in_each_name_position() {
    // A freed word is an ordinary name in all four positions: a `set` target, a
    // record key, a function parameter and a module name.
    let source = "\
to twice(done)
    give back done * 2
end
set parallel to 2
set ask to twice(parallel)
set that to ask
say that
";
    let output = run(source)
        .unwrap_or_else(|error| panic!("freed words should be ordinary names: {}", error));

    assert_eq!(
        output,
        vec!["4".to_string()],
        "a freed word did not survive as a parameter and a local name"
    );

    // A word the parser owns is still refused, still by name, in each position.
    // Each rejection has to carry a span — the reader has to be able to find the
    // word — and has to name the word rather than a `TokenKind` from inside the
    // implementation. `parse_failure` panics on a parser error without a span,
    // so the span is asserted by being able to reach the column at all.
    for (word, source, column) in [
        ("if", "set if to 1\n", 5),
        ("if", "set r to { if: 1 }\n", 12),
        ("if", "set f to (if) give back 1\n", 11),
        ("if", "import if\n", 8),
    ] {
        let (message, (line, at)) = parse_failure(source)
            .unwrap_or_else(|| panic!("`{}` should be refused", source.trim()));

        assert!(
            message.contains(word),
            "`{}` in `{}` should name the offending word: {}",
            word,
            source.trim(),
            message
        );
        assert!(
            !message.contains("TokenKind::"),
            "`{}` in `{}` names an internal type instead of the word: {}",
            word,
            source.trim(),
            message
        );
        assert_eq!(
            (line, at),
            (1, column),
            "`{}` should be refused with a span pointing at the offending word",
            source.trim()
        );
    }
}

#[test]
fn edge_freed_word_keeps_working_inside_records_lists_and_fields() {
    // The point of freeing a word is that it stops being special everywhere, not
    // only in a `set`. A record key, a list element, a field read and a string
    // all have to treat it as an ordinary name.
    let source = "\
set row to { new: \"a\", that: \"b\" }
set names to [\"when\", \"done\", \"wait\"]
say row.new
say row.that
say names[0]
say names[2]
";
    let output =
        run(source).unwrap_or_else(|error| panic!("freed words should work everywhere: {}", error));

    assert_eq!(
        output,
        vec![
            "a".to_string(),
            "b".to_string(),
            "when".to_string(),
            "wait".to_string(),
        ],
        "a freed word did not survive as a record key, a list element or a field"
    );
}

#[test]
fn edge_freed_word_is_still_an_ordinary_binding() {
    // A freed word reads as an identifier everywhere an identifier reads, which
    // includes being rebound and being read before it is set only where the
    // analyzer would have complained about any other name.
    let source = "\
set when to 1
set when to when + 1
for each done in [1, 2]
    set when to when + done
end
say when
";
    let output = run(source)
        .unwrap_or_else(|error| panic!("a freed word should bind and rebind: {}", error));

    assert_eq!(
        output,
        vec!["5".to_string()],
        "a freed word did not behave as an ordinary binding"
    );
}

#[test]
fn edge_a_word_is_not_reserved_by_accident_of_being_a_prefix() {
    // Freeing is by whole word: `async` is an identifier, `async_task` is a
    // different identifier, and neither takes the other's meaning.
    let source = "set async_task to 1\nset async to 2\nsay async_task\nsay async\n";
    let output = run(source)
        .unwrap_or_else(|error| panic!("a freed word must not shadow a prefix: {}", error));

    assert_eq!(
        output,
        vec!["1".to_string(), "2".to_string()],
        "a freed word collided with a longer name that starts with it"
    );

    // And the reverse: a reserved word is refused even when it is glued to
    // nothing at all, which is what the word-boundary match buys.
    assert!(
        Lexer::tokenize("if").unwrap()[0].kind != TokenKind::Identifier("if".to_string()),
        "`if` must still lex as a keyword"
    );
    assert_eq!(
        Lexer::tokenize("async").unwrap()[0].kind,
        TokenKind::Identifier("async".to_string()),
        "`async` must lex as an identifier"
    );
}

// ---------------------------------------------------------------------------
// The words other phases own
// ---------------------------------------------------------------------------

#[test]
fn words_owned_by_other_phases_still_fail_the_same_way() {
    // `until` belongs to phase-040 and `might fail` to phase-038. This phase
    // must not absorb them, and must not quietly change how they are refused
    // either: the word is still reserved, and a use the parser cannot read is
    // still a parser error.
    for (word, kind) in [
        ("until", "Until"),
        ("might", "MightFail"),
        ("fail", "MightFail"),
    ] {
        assert!(
            Lexer::keywords().contains(&word),
            "`{}` must stay reserved for its owning phase",
            word
        );
        assert!(
            parse_error(&format!("{}\n", word)).is_some(),
            "`{}` is reserved and still unread by the parser, so it must be refused",
            word
        );
        assert!(
            PARSER_SOURCE.contains(&format!("TokenKind::{}", kind)),
            "`{}` should be handled by phase-038/040, not by this phase",
            word
        );
    }
}

// ---------------------------------------------------------------------------
// The documentation says the same thing as the lexer
// ---------------------------------------------------------------------------

/// The words `docs/GRAMMAR.md` §1.3 lists, read out of the fenced block that
/// holds the table. The one-word forms only: the table also spells the two-word
/// keywords `give back` and `might fail`.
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

#[test]
fn the_documented_keyword_set_is_the_lexers_keyword_set() {
    let documented = grammar_keywords();
    let reserved = Lexer::keywords();

    let listed_but_not_reserved: Vec<&str> = documented
        .iter()
        .filter(|word| !reserved.contains(&word.as_str()))
        .map(|word| word.as_str())
        .collect();
    assert!(
        listed_but_not_reserved.is_empty(),
        "docs/GRAMMAR.md §1.3 lists {} word(s) the lexer does not reserve, so a \
         program cannot use them: {}",
        listed_but_not_reserved.len(),
        listed_but_not_reserved.join(", ")
    );

    let reserved_but_not_listed: Vec<&str> = reserved
        .iter()
        .filter(|word| !documented.contains(&word.to_string()))
        .copied()
        .collect();
    assert!(
        reserved_but_not_listed.is_empty(),
        "the lexer reserves {} word(s) docs/GRAMMAR.md §1.3 does not list: {}",
        reserved_but_not_listed.len(),
        reserved_but_not_listed.join(", ")
    );
}

#[test]
fn spec_no_longer_promises_the_forms_this_phase_freed() {
    // SPEC.md documented `async`, `wait`, `parallel` and `done` as working
    // syntax. They are identifiers now, and the section says so where a reader
    // of the async section will look, not only in the appendix at the end.
    let asynchronous = SPEC
        .split("## Asynchronous Programming")
        .nth(1)
        .and_then(|rest| rest.split("\n## ").next())
        .expect("SPEC.md must keep an Asynchronous Programming section");

    assert!(
        asynchronous.contains("Not implemented"),
        "the Asynchronous Programming section must say the form is not implemented"
    );

    for word in FREED {
        assert!(
            !SPEC.contains(&format!("| {} |", word)),
            "SPEC.md's keyword appendix still lists `{}` as a keyword",
            word
        );
    }

    // The two-word forms the lexer does spell as one keyword stay documented.
    for phrase in TWO_WORD {
        assert!(
            SPEC.contains(phrase),
            "SPEC.md should still document `{}`",
            phrase
        );
        assert!(
            GRAMMAR.contains(phrase),
            "docs/GRAMMAR.md should still document `{}`",
            phrase
        );
    }

    // § Keywords is the first table a reader meets, and it has to agree with the
    // appendix. A freed word listed here is a promise the parser cannot keep,
    // whatever the appendix says three hundred lines later.
    let keywords_section = SPEC
        .split("### Keywords")
        .nth(1)
        .and_then(|rest| rest.split("\n## ").next())
        .expect("SPEC.md must keep a Keywords section under the lexical structure");
    let listed = listed_keyword_words(keywords_section);
    for word in FREED {
        assert!(
            !listed.iter().any(|listed| listed == word),
            "SPEC.md § Keywords lists `{}` as a keyword; it is an ordinary identifier \
             since this phase",
            word
        );
    }

    // Neither the async forms nor object instantiation may be written as working
    // syntax anywhere but under a Not-implemented note. `wait` and `new` are
    // names a program may bind, so `wait network.get(...)` and `new Person` are
    // two expressions in a row and a parse error.
    for (name, document) in [("SPEC.md", SPEC), ("docs/GRAMMAR.md", GRAMMAR)] {
        for promise in ["wait network.get", "wait network.post", "new Person"] {
            for section in sections_containing(document, promise) {
                assert!(
                    section.to_lowercase().contains("not implemented"),
                    "{} writes `{}` in `{}`, which does not say the form is Not \
                     implemented; `wait` and `new` are ordinary identifiers, so the form \
                     is a parse error rather than syntax",
                    name,
                    promise,
                    heading_of(&section)
                );
            }
        }
    }
}

/// The keyword words a Markdown table in `section` lists, split on every
/// separator a table row uses, so a cell written `set, constant, to` or
/// `if/then/else/end` yields its words and not the cell.
fn listed_keyword_words(section: &str) -> Vec<String> {
    section
        .lines()
        .filter(|line| line.starts_with('|'))
        .flat_map(|line| line.trim_matches('|').split('|'))
        .flat_map(|cell| cell.split([',', '/', ' ', '`']))
        .map(|word| word.trim().to_lowercase())
        .filter(|word| !word.is_empty() && !word.chars().all(|c| c == '-'))
        .collect()
}

/// Every section of a Markdown document: the text from one heading to the next,
/// heading of either level.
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

/// The sections of `document` that mention `needle`.
fn sections_containing(document: &str, needle: &str) -> Vec<String> {
    sections_of(document)
        .into_iter()
        .filter(|section| section.contains(needle))
        .collect()
}

/// The heading line of a section, for a message that has to say where it looked.
fn heading_of(section: &str) -> &str {
    section
        .lines()
        .find(|line| line.starts_with('#'))
        .unwrap_or("<no heading>")
}

#[test]
fn a_freed_word_is_only_spelled_as_a_keyword_under_a_not_implemented_note() {
    // A freed word may still appear in the grammar as the shape a future
    // implementation has to match — `when_statement`, `async_call`,
    // `parallel_block`, `object_literal` all do. What it may not do is sit in a
    // section that reads as live grammar, because a reader writes the production
    // down and the program then dies in the parser. Every section that spells one
    // has to say out loud that nothing in it parses today.
    for word in FREED {
        for section in sections_containing(GRAMMAR, &format!("'{}'", word)) {
            assert!(
                section.to_lowercase().contains("not implemented"),
                "docs/GRAMMAR.md spells `'{}'` as a keyword in `{}`, which does not say the \
                 form is Not implemented; a freed word is an identifier, so a production that \
                 reads it is a promise the parser cannot keep",
                word,
                heading_of(&section)
            );
        }
    }
}

// ---------------------------------------------------------------------------
// The production-level guard (phase-115).
//
// The tests above own the reserved-keyword table in GRAMMAR.md §1.3. The module
// below owns every other EBNF production in the document.
// ---------------------------------------------------------------------------

mod grammar_conformance {
    use redblue::lexer::{Lexer, TokenKind};
    use redblue::Error;

    // Every production `docs/GRAMMAR.md` writes down is either exercised by a
    // program that parses or carries a Not Implemented note.
    //
    // `tests/keyword_reservation_test.rs` reads exactly one thing out of the
    // grammar: the reserved-keyword table in §1.3. Nothing checked any other
    // production, so a form could sit in the document as live syntax while the
    // parser refused it — and three audits re-found exactly that by hand.
    //
    // This file is the missing half. It parses the EBNF productions out of every
    // fenced block in `docs/GRAMMAR.md`, and requires each one to have a single
    // entry in [`SPECS`] that says one of two things:
    //
    // * `Kind::Parses` — at least one sample is accepted by the lexer and parser.
    //   Accepted samples are checked for syntax only; refused samples are checked
    //   through the whole front end (lexer, parser and analyzer), because some
    //   forms — an annotated function declaration, `$_` outside a session — are
    //   read by the parser and rejected later. If the production's own note says
    //   part of it is Not Implemented, it also has a refused sample for that part,
    //   so a half-implemented production is written down honestly instead of being
    //   called working.
    // * `Kind::NotImplemented` — the production carries a Not Implemented note in
    //   the document, has no accepted samples, and every refused sample is
    //   refused by the front end. That is the direction that keeps a marker from
    //   going stale into a lie: the day the parser starts reading the form, the
    //   refusal sample stops failing and this test goes red. An accepted sample
    //   on such an entry is reported even if some other sample is refused,
    //   because the entry claims the whole production is unavailable.
    //
    // A production with no entry, or an entry whose production no longer exists,
    // is a failure. The checked-in negative cases below prove both directions:
    // adding a production without a sample or a marker is reported, and putting a
    // Not Implemented marker on a production that parses is reported too. A
    // blanket marker is reported even when the entry also carries a refused
    // alternative; only a note that names a refused form ("in the annotated
    // form") is treated as a partial note on a production that parses.
    //
    // A literal is not left behind either: every quoted word of two or more
    // characters anywhere in a production (`'record'`, `'give back'`, `'extends'`)
    // and every quoted literal at the top level (`'+'`, `'!='`, `'{'`) must
    // appear in an accepted or refused sample, so a production cannot pass on
    // one spelling while another spelling it documents is refused, nor carry a
    // word the front end does not read. A refused sample on a `Kind::Parses`
    // entry pins an alternative the document still lists but the front end
    // refuses today; the day it parses, the sample stops being refused and the
    // test goes red.
    //
    // The keyword table is untouched: `tests/keyword_reservation_test.rs` still
    // owns §1.3 and still runs beside this file.

    const GRAMMAR: &str = include_str!("../docs/GRAMMAR.md");

    // ---------------------------------------------------------------------------
    // The conformance table
    // ---------------------------------------------------------------------------

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Kind {
        Parses,
        NotImplemented,
    }

    /// One entry per EBNF production in `docs/GRAMMAR.md`.
    ///
    /// `rhs_contains` disambiguates a name the document writes more than once
    /// (`declaration` has three forms, `for_statement` two, `method_decl` two).
    /// For a name written once it is empty and matches that name's only production.
    struct Spec {
        name: &'static str,
        rhs_contains: &'static str,
        kind: Kind,
        accepted: &'static [&'static str],
        refused: &'static [&'static str],
    }

    const SPECS: &[Spec] = &[
    // §1.1 Whitespace and Comments
    Spec {
        name: "whitespace",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["set a to 1\n"],
        refused: &[],
    },
    Spec {
        name: "comment",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["// a comment\nset a to 1\n"],
        refused: &[],
    },
    Spec {
        name: "newline",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["set a to 1\nset b to 2\n"],
        refused: &[],
    },
    // §1.2 Identifiers
    Spec {
        name: "identifier",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["set name to 1\n"],
        refused: &[],
    },
    Spec {
        name: "letter",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["set name to 1\n"],
        refused: &[],
    },
    Spec {
        name: "digit",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["set n to 1\n"],
        refused: &[],
    },
    // `$_` is the session's last value, so the analyzer refuses it outside a
    // session; this sample pins the lexer and parser spelling only.
    Spec {
        name: "last_value",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say $_\n"],
        refused: &[],
    },
    // §1.3 Keywords (Reserved) — the table is pinned by keyword_reservation_test.
    Spec {
        name: "keywords",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["set x to 1\n"],
        refused: &[],
    },
    // §1.4 Literals
    Spec {
        name: "number_literal",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say 1.5\n"],
        refused: &[],
    },
    Spec {
        name: "exponent",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say 1e3\n"],
        refused: &[],
    },
    Spec {
        name: "text_literal",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say \"hi\"\n"],
        refused: &[],
    },
    Spec {
        name: "escape",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say \"a\\nb\"\n"],
        refused: &[],
    },
    Spec {
        name: "hex_digit",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say \"\\u0041\"\n"],
        refused: &[],
    },
    Spec {
        name: "boolean_literal",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say yes\n", "say no\n"],
        refused: &[],
    },
    Spec {
        name: "nothing_literal",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say nothing\n"],
        refused: &[],
    },
    Spec {
        name: "list_literal",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say [1, 2]\n", "say []\n"],
        refused: &[],
    },
    Spec {
        name: "record_literal",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say {a: 1}\n"],
        refused: &[
            "set r to {\n    a: 1\n}\n",
            "set r to record {x: 1}\n",
        ],
    },
    Spec {
        name: "property",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say {a: 1}\n"],
        refused: &[],
    },
    // §1.5 Operators
    Spec {
        name: "add_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say 1 + 2\n"],
        refused: &[],
    },
    Spec {
        name: "sub_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say 1 - 2\n"],
        refused: &[],
    },
    Spec {
        name: "mul_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say 2 * 3\n"],
        refused: &[],
    },
    Spec {
        name: "div_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say 6 / 2\n"],
        refused: &[],
    },
    Spec {
        name: "mod_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say 5 mod 2\n", "say 5 % 2\n"],
        refused: &[],
    },
    Spec {
        name: "eq_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &[
            "say 1 is 1\n",
            "say 1 is equal to 1\n",
            "say 1 == 1\n",
            "say 1 = 1\n",
        ],
        refused: &[],
    },
    Spec {
        name: "neq_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say 1 is not 2\n", "say 1 != 2\n"],
        refused: &["say 1 isnt 2\n"],
    },
    Spec {
        name: "lt_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say 1 is less than 2\n", "say 1 < 2\n"],
        refused: &[],
    },
    Spec {
        name: "lte_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &[
            "say 1 is less than or equal to 2\n",
            "say 1 <= 2\n",
        ],
        refused: &[],
    },
    Spec {
        name: "gt_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say 1 is greater than 0\n", "say 1 > 0\n"],
        refused: &[],
    },
    Spec {
        name: "gte_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &[
            "say 1 is greater than or equal to 1\n",
            "say 1 >= 1\n",
        ],
        refused: &[],
    },
    Spec {
        name: "and_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say yes and no\n"],
        refused: &["say yes && no\n"],
    },
    Spec {
        name: "or_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say yes or no\n"],
        refused: &["say yes || no\n"],
    },
    Spec {
        name: "not_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say not yes\n", "say !yes\n"],
        refused: &[],
    },
    Spec {
        name: "in_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say 1 is in [1]\n"],
        refused: &["say 1 in [1]\n"],
    },
    Spec {
        name: "has_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["object Counter\n    has count\nend\n"],
        refused: &[],
    },
    Spec {
        name: "of_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say length of [1]\n"],
        refused: &[],
    },
    Spec {
        name: "to_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["set x to 1\n"],
        refused: &[],
    },
    // §2 Type System — Not implemented as a whole; each sample is refused.
    Spec {
        name: "type_expression",
        rhs_contains: "",
        kind: Kind::NotImplemented,
        accepted: &[],
        refused: &["set x : number to 1\n", "set x : nothing to 1\n"],
    },
    Spec {
        name: "primitive_type",
        rhs_contains: "",
        kind: Kind::NotImplemented,
        accepted: &[],
        refused: &[
            "set x : number to 1\n",
            "set x : text to 1\n",
            "set x : yes/no to 1\n",
        ],
    },
    Spec {
        name: "list_type",
        rhs_contains: "",
        kind: Kind::NotImplemented,
        accepted: &[],
        refused: &["set x : list of number to 1\n"],
    },
    Spec {
        name: "record_type",
        rhs_contains: "",
        kind: Kind::NotImplemented,
        accepted: &[],
        refused: &["set x : record of { a: number } to 1\n"],
    },
    Spec {
        name: "type_field",
        rhs_contains: "",
        kind: Kind::NotImplemented,
        accepted: &[],
        refused: &["set x : record of { a: number } to 1\n"],
    },
    Spec {
        name: "object_type",
        rhs_contains: "",
        kind: Kind::NotImplemented,
        accepted: &[],
        refused: &[
            "set x : object Person to 1\n",
            "set x : object Person extends Base to 1\n",
        ],
    },
    Spec {
        name: "function_type",
        rhs_contains: "",
        kind: Kind::NotImplemented,
        accepted: &[],
        refused: &[
            "set x : function to number to 1\n",
            "set x : function(number) to number to 1\n",
        ],
    },
    Spec {
        name: "generic_type",
        rhs_contains: "",
        kind: Kind::NotImplemented,
        accepted: &[],
        refused: &["set x : box of number and text to 1\n"],
    },
    Spec {
        name: "union_type",
        rhs_contains: "",
        kind: Kind::NotImplemented,
        accepted: &[],
        refused: &["set x : number or text to 1\n"],
    },
    // §3.1 Module
    Spec {
        name: "module",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["module Helpers\n    say \"a\"\nend\n"],
        refused: &[],
    },
    Spec {
        name: "import_statement",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["import files\n", "import files as f\n"],
        refused: &[],
    },
    Spec {
        name: "export_statement",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &[
            "module Helpers\n    to helper()\n        say \"a\"\n    end\n    export helper\nend\n",
            "module Helpers\n    say \"a\"\n    export all\nend\n",
        ],
        refused: &[],
    },
    // §3.2 Standalone Script
    Spec {
        name: "script",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say \"a\"\n"],
        refused: &[],
    },
    // §4.1 Declaration Statements
    Spec {
        name: "declaration",
        rhs_contains: "'set' identifier [ ':'",
        kind: Kind::Parses,
        accepted: &["set x to 1\n"],
        refused: &["set x : number to 1\n"],
    },
    Spec {
        name: "declaration",
        rhs_contains: "'set' identifier { ','",
        kind: Kind::Parses,
        accepted: &["set x, y to 1, 2\n"],
        refused: &[],
    },
    Spec {
        name: "declaration",
        rhs_contains: "'constant' identifier",
        kind: Kind::Parses,
        accepted: &["constant C to 1\n"],
        refused: &["constant C : number to 1\n"],
    },
    // §4.2 Assignment Statements — written with `set`; the bare form is refused.
    Spec {
        name: "assignment",
        rhs_contains: "",
        kind: Kind::NotImplemented,
        accepted: &[],
        refused: &[
            "set x to 1\nx to 2\n",
            "set r to {a: 1}\nr.a to 2\n",
            "set xs to [1]\nxs[0] to 2\n",
        ],
    },
    // §4.3 Control Flow Statements
    Spec {
        name: "if_statement",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &[
            "if 1 is 1 then\n    say \"a\"\nelse if 1 is 2 then\n    say \"b\"\nelse\n    say \"c\"\nend\n",
        ],
        refused: &[],
    },
    Spec {
        name: "when_statement",
        rhs_contains: "",
        kind: Kind::NotImplemented,
        accepted: &[],
        refused: &["when 1\n    case 1 then 2\nelse 3\nend\n"],
    },
    Spec {
        name: "unless_statement",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["unless 1 is 2 then\n    say \"a\"\nend\n"],
        refused: &[],
    },
    Spec {
        name: "for_statement",
        rhs_contains: "'for' 'each' identifier 'in'",
        kind: Kind::Parses,
        accepted: &["for each x in [1]\n    say x\nend\n"],
        refused: &[],
    },
    Spec {
        name: "for_statement",
        rhs_contains: "'for' 'each' identifier 'from'",
        kind: Kind::Parses,
        accepted: &[
            "for each x from 1 to 3\n    say x\nend\n",
            "for each x from 1 to 3 by 1\n    say x\nend\n",
        ],
        refused: &[],
    },
    Spec {
        name: "repeat_statement",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["repeat 3 times\n    say \"a\"\nend\n"],
        refused: &[],
    },
    Spec {
        name: "while_statement",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["while 1 is 2\n    say \"a\"\nend\n"],
        refused: &[],
    },
    Spec {
        name: "repeat_until",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["set n to 0\nrepeat\n    set n to n + 1\nuntil n is 1\n"],
        refused: &[],
    },
    // §4.4 Jump Statements
    Spec {
        name: "break_statement",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["for each x in [1]\n    break\nend\n"],
        refused: &[],
    },
    Spec {
        name: "skip_statement",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["for each x in [1]\n    skip\nend\n"],
        refused: &[],
    },
    Spec {
        name: "return_statement",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &[
            "to f()\n    return 1\nend\n",
            "to f()\n    give back 1\nend\n",
        ],
        refused: &[],
    },
    // §4.5 Function Declaration — bare form parses; annotations do not.
    Spec {
        name: "function_decl",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["to f()\n    say \"a\"\nend\n"],
        refused: &[
            "to f(a) needs number\n    give back a\nend\n",
            "to f(a) gives number\n    give back a\nend\n",
        ],
    },
    Spec {
        name: "parameter",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["to f(x)\n    give back x\nend\n"],
        refused: &[
            "to f(x : number)\n    give back x\nend\n",
            "to f(x of number)\n    give back x\nend\n",
        ],
    },
    // §4.6 Object Declaration
    Spec {
        name: "object_decl",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &[
            "object Counter\n    has count\nend\n",
            "object Base\n    has n\nend\nobject Tally extends Base\n    has total\nend\n",
        ],
        refused: &[],
    },
    Spec {
        name: "property_decl",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &[
            "object Counter\n    has count\nend\n",
            "object Counter\n    has count default 1\nend\n",
        ],
        refused: &["object Counter\n    has count : number\nend\n"],
    },
    Spec {
        name: "method_decl",
        rhs_contains: "'to' identifier [",
        kind: Kind::Parses,
        accepted: &[
            "object Counter\n    has count\n    to bump()\n        set this.count to 1\n    end\nend\n",
        ],
        refused: &[],
    },
    Spec {
        name: "method_decl",
        rhs_contains: "'to' 'can' identifier",
        kind: Kind::Parses,
        accepted: &[
            "object Counter\n    has count\n    to can bump()\n        set this.count to 1\n    end\nend\n",
        ],
        refused: &[],
    },
    // §4.7 Try Statement
    Spec {
        name: "try_statement",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &[
            "try\n    say \"a\"\ncatch error\n    say \"b\"\nfinally\n    say \"c\"\nend\n",
            "try\n    say \"a\"\ncatch error of Runtime e\n    say \"b\"\nend\n",
        ],
        refused: &[],
    },
    Spec {
        name: "failure_kind",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &[
            "try\n    say \"a\"\ncatch error of Runtime e\n    say \"b\"\nend\n",
            "try\n    say \"a\"\ncatch error of Error e\n    say \"b\"\nend\n",
            "try\n    say \"a\"\ncatch error of Io e\n    say \"b\"\nend\n",
            "try\n    say \"a\"\ncatch error of Limit e\n    say \"b\"\nend\n",
        ],
        refused: &[],
    },
    // §4.8 Async Statements — Not implemented as a whole.
    Spec {
        name: "async_function",
        rhs_contains: "",
        kind: Kind::NotImplemented,
        accepted: &[],
        refused: &["async to f()\n    say \"a\"\nend\n"],
    },
    Spec {
        name: "async_call",
        rhs_contains: "",
        kind: Kind::NotImplemented,
        accepted: &[],
        refused: &["async set x to 1\n"],
    },
    Spec {
        name: "parallel_block",
        rhs_contains: "",
        kind: Kind::NotImplemented,
        accepted: &[],
        refused: &["parallel\n    wait\nuntil done\n"],
    },
    // §4.9 Expression Statement
    Spec {
        name: "expression_stmt",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["1 + 2\n"],
        refused: &[],
    },
    // §5.1 Primary Expressions
    Spec {
        name: "primary",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &[
            "set x to 1\nsay x\n",
            "say (1)\n",
            "say [1]\n",
            "say {a: 1}\n",
            "say to (x) give back x\n",
            "say length of [1]\n",
        ],
        refused: &[],
    },
    // §5.2 Postfix Expressions
    Spec {
        name: "postfix",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &[
            "set r to {a: 1}\nsay r.a\n",
            "to f(x)\n    give back x\nend\nsay f(1)\n",
            "say [1][0]\n",
            "say [1] at 0\n",
        ],
        refused: &[],
    },
    // §5.3 Prefix Expressions
    Spec {
        name: "prefix",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say not yes\n", "say !yes\n", "say -1\n"],
        refused: &[],
    },
    // §5.4 Multiplicative Expressions
    Spec {
        name: "multiplicative",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say 2 * 3\n", "say 6 / 2\n", "say 5 mod 2\n", "say 5 % 2\n"],
        refused: &[],
    },
    // §5.5 Additive Expressions
    Spec {
        name: "additive",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say 1 + 2\n", "say 3 - 1\n"],
        refused: &[],
    },
    // §5.6 Comparison Expressions
    Spec {
        name: "comparison",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &[
            "say 1 is 1\n",
            "say 1 is equal to 1\n",
            "say 1 = 1\n",
            "say 1 is not 2\n",
            "say 1 is less than 2\n",
            "say 1 is greater than 0\n",
            "say 1 is less than or equal to 1\n",
            "say 1 is greater than or equal to 1\n",
            "say 1 is in [1]\n",
            "say 1 == 1\n",
            "say 1 != 2\n",
            "say 1 < 2\n",
            "say 1 > 0\n",
            "say 1 <= 1\n",
            "say 1 >= 1\n",
        ],
        refused: &["say 1 in [1]\n"],
    },
    // §5.7 Logical AND Expressions
    Spec {
        name: "logical_and",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say yes and no\n"],
        refused: &[],
    },
    // §5.8 Logical OR Expressions
    Spec {
        name: "logical_or",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say yes or no\n"],
        refused: &[],
    },
    // §5.9 Conditional Expression (Ternary) — neither form parses.
    Spec {
        name: "conditional",
        rhs_contains: "",
        kind: Kind::NotImplemented,
        accepted: &[],
        refused: &["say 1 ? 2 : 3\n", "say 1 if yes else 2\n"],
    },
    // §5.10 Assignment Expression — assignment is the `set` declaration.
    Spec {
        name: "assignment_expr",
        rhs_contains: "",
        kind: Kind::NotImplemented,
        accepted: &[],
        refused: &["set x to 1\nx to 2\n"],
    },
    // §5.11 Expression (Final) — the `might fail` alternative parses.
    Spec {
        name: "expression",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &[
            "set x to might fail files.read(\"x\")\n",
            "say 1 + 2\n",
        ],
        refused: &[],
    },
    // §6 Function Literals
    Spec {
        name: "function_literal",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &[
            "say to (x) give back x\n",
            "say to (x) give back x end\n",
        ],
        refused: &[],
    },
    // §7 Object Literals — Not implemented.
    Spec {
        name: "object_literal",
        rhs_contains: "",
        kind: Kind::NotImplemented,
        accepted: &[],
        refused: &["new Person(1)\n"],
    },
];

    // ---------------------------------------------------------------------------
    // Reading the document
    // ---------------------------------------------------------------------------

    /// One EBNF production read out of `docs/GRAMMAR.md`.
    struct Production {
        /// The heading the production is written under, for a failure message.
        section: String,
        /// Prose before the section's first fence. A section that opens with
        /// "Not implemented" marks every production in it.
        section_preamble: String,
        /// Comment lines directly above this production, which is how §4.1, §4.3,
        /// §4.5, §4.6 and the productions this phase corrected carry their note.
        local_context: String,
        name: String,
        /// Whitespace-collapsed right-hand side, with inline `//` comments removed.
        rhs: String,
    }

    impl Production {
        /// Whether the document marks this production Not Implemented, either
        /// directly above it or by a section that opens with the marker.
        fn marked_not_implemented(&self) -> bool {
            if self
                .local_context
                .to_lowercase()
                .contains("not implemented")
            {
                return true;
            }

            let preamble = self
                .section_preamble
                .trim_start_matches(|c: char| c == '*' || c == '#' || c.is_whitespace());
            preamble.to_lowercase().starts_with("not implemented")
        }

        /// Whether a Not Implemented note marks only part of the production
        /// rather than refusing the whole thing. A partial note carries the
        /// structured `(partial)` marker; its prose is otherwise free to name
        /// the form in whatever words are clearest.
        fn has_partial_note(&self) -> bool {
            self.local_context.lines().any(|line| {
                let lower = line.to_lowercase();
                lower.contains("not implemented") && lower.contains("(partial)")
            })
        }

        /// The literals a partial note says are not read, restricted to the
        /// production's own literals so prose cannot excuse an unrelated token.
        ///
        /// Only the spelling the note reports as unread (`isnt`, `&&`, `||`) is
        /// exempt. A token the note merely tells the reader to write instead
        /// (`is not`, `!=`, `and`, `or`) is an implemented spelling and must
        /// still be exercised by an accepted sample.
        fn noted_literals(&self) -> Vec<&str> {
            let literals = exercised_literals(&self.rhs);
            let mut out = Vec::new();

            for line in self.local_context.lines() {
                let lower = line.to_lowercase();
                let Some(unread_at) = lower.find("not read") else {
                    continue;
                };
                let mut rest = &line[..unread_at];

                while let Some(start) = rest.find('`') {
                    let after_open = &rest[start + 1..];
                    let Some(end) = after_open.find('`') else {
                        break;
                    };
                    let candidate = &after_open[..end];
                    if literals.contains(&candidate) && !out.contains(&candidate) {
                        out.push(candidate);
                    }
                    rest = &after_open[end + 1..];
                }
            }

            out
        }

        /// Whether a Not Implemented note refuses the whole production. A
        /// partial note is honest only for the literals it actually names, or
        /// for a production whose annotated alternatives mention
        /// `type_expression`; any other Not Implemented line is a blanket
        /// marker and must be reported on a production that parses.
        fn blanket_not_implemented(&self) -> bool {
            if !self.marked_not_implemented() {
                return false;
            }

            let local_note = self
                .local_context
                .to_lowercase()
                .contains("not implemented");
            if !local_note {
                return true;
            }

            self.local_context.lines().any(|line| {
                let lower = line.to_lowercase();
                lower.contains("not implemented") && !lower.contains("(partial)")
            })
        }
    }

    /// The text before an inline `//` comment, ignoring a `//` inside an EBNF
    /// quoted literal (`comment = '//' { … }`).
    fn strip_comment(line: &str) -> &str {
        let mut in_quote = false;

        for (index, c) in line.char_indices() {
            if c == '\'' {
                in_quote = !in_quote;
            } else if !in_quote && c == '/' && line.as_bytes().get(index + 1) == Some(&b'/') {
                return &line[..index];
            }
        }

        line
    }

    /// The trailing `//` comment of a line, ignoring a `//` inside an EBNF
    /// quoted literal.
    fn trailing_comment(line: &str) -> Option<&str> {
        let mut in_quote = false;

        for (index, c) in line.char_indices() {
            if c == '\'' {
                in_quote = !in_quote;
            } else if !in_quote && c == '/' && line.as_bytes().get(index + 1) == Some(&b'/') {
                return Some(&line[index + 2..]);
            }
        }

        None
    }

    fn trailing_operator_char(c: char) -> bool {
        matches!(
            c,
            '+' | '-' | '*' | '/' | '%' | '=' | '!' | '<' | '>' | '&' | '|' | '^' | '~' | '?' | ':'
        )
    }

    /// The operator spellings a trailing `//` comment shows as an equivalent of
    /// the production (`// ==`, `// &&`, `// modulo (same as '%')`). A comment is
    /// part of the document's promise, so the guard reads it rather than
    /// stripping it and letting a refused spelling hide there.
    fn trailing_comment_spellings(line: &str) -> Vec<String> {
        let Some(comment) = trailing_comment(line) else {
            return Vec::new();
        };

        let mut out = Vec::new();
        let mut in_quote = false;
        let mut quoted_start = 0;

        for (index, c) in comment.char_indices() {
            if c != '\'' {
                continue;
            }
            if in_quote {
                let literal = &comment[quoted_start..index];
                if !literal.is_empty() && !literal.contains('\\') {
                    out.push(literal.to_string());
                }
            } else {
                quoted_start = index + 1;
            }
            in_quote = !in_quote;
        }

        let mut run = String::new();
        let mut in_quote = false;

        for c in comment.chars() {
            if c == '\'' {
                in_quote = !in_quote;
                if !run.is_empty() {
                    out.push(std::mem::take(&mut run));
                }
                continue;
            }
            if !in_quote && trailing_operator_char(c) {
                run.push(c);
            } else if !run.is_empty() {
                out.push(std::mem::take(&mut run));
            }
        }
        if !run.is_empty() {
            out.push(run);
        }

        out.retain(|spelling| !spelling.is_empty());
        out.dedup();
        out
    }

    fn with_trailing_spellings(rhs: &str, line: &str) -> String {
        let mut out = rhs.to_string();
        for spelling in trailing_comment_spellings(line) {
            out.push_str(" '");
            out.push_str(&spelling);
            out.push('\'');
        }
        out
    }

    /// The production a line starts, if it starts one: `name = rhs`.
    fn production_start(line: &str) -> Option<(String, String)> {
        let code = strip_comment(line);
        let (lhs, rhs) = code.split_once('=')?;
        let name = lhs.trim();

        let mut chars = name.chars();
        let first = chars.next()?;
        if !first.is_ascii_lowercase() {
            return None;
        }
        if !chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_') {
            return None;
        }

        Some((name.to_string(), with_trailing_spellings(rhs.trim(), line)))
    }

    /// Whether a line in a fence looks like it was meant to start a production,
    /// even if [`production_start`] would not accept its name. This catches a
    /// rule written with an uppercase letter, a hyphen or another `name = rhs`
    /// spelling that the reader would otherwise drop silently.
    fn production_candidate(line: &str) -> bool {
        let code = strip_comment(line).trim();
        let Some(first) = code.chars().next() else {
            return false;
        };
        if !(first.is_ascii_alphabetic() || first == '_') {
            return false;
        }
        code.contains('=')
    }

    /// The lines inside fenced blocks that look like productions, so the guard
    /// can prove [`documented_productions`] did not skip one.
    fn production_candidates(document: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut in_fence = false;

        for line in document.lines() {
            if line.trim_start().starts_with("```") {
                in_fence = !in_fence;
                continue;
            }
            if in_fence && production_candidate(line) {
                out.push(line.trim().to_string());
            }
        }

        out
    }

    /// Collapses the whitespace of a right-hand side so a continuation line joins
    /// the line above it the same way however it is indented.
    fn normalize(rhs: &str) -> String {
        rhs.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Nonterminals the grammar uses but does not define with its own
    /// production. They are prose-level placeholders ("any character except a
    /// newline") or slots described beside the rule rather than as EBNF.
    const EXTERNAL_NONTERMINALS: &[&str] = &[
        "any_character_except_newline",
        "any_unicode_character_except_quote",
        "argument",
        "call",
        "literal",
        "pattern",
        "statement",
        "unicode_letter",
    ];

    /// The lowercase names a right-hand side references, with quoted literals
    /// removed so `'is equal to'` does not contribute four references.
    fn nonterminal_references(rhs: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut current = String::new();
        let mut in_quote = false;

        for c in rhs.chars() {
            if c == '\'' {
                in_quote = !in_quote;
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
                continue;
            }
            if in_quote {
                continue;
            }
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' {
                current.push(c);
            } else if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
        }
        if !current.is_empty() {
            out.push(current);
        }

        out.retain(|token| token.starts_with(|c: char| c.is_ascii_lowercase()));
        out
    }

    /// The nonterminal references that name neither a production nor one of the
    /// known-external placeholders. A typo such as `set_statement` used to sit
    /// here without a definition, and nothing noticed.
    fn unresolved_references(document: &str) -> Vec<String> {
        let productions = documented_productions(document);
        let defined: Vec<&str> = productions
            .iter()
            .map(|production| production.name.as_str())
            .collect();
        let mut out = Vec::new();

        for production in &productions {
            for reference in nonterminal_references(&production.rhs) {
                if defined.contains(&reference.as_str())
                    || EXTERNAL_NONTERMINALS.contains(&reference.as_str())
                    || out.contains(&reference)
                {
                    continue;
                }
                out.push(reference);
            }
        }

        out
    }

    /// Operator spellings whose home production is known, paired with that
    /// production. The literal check walks document to samples; this pins the
    /// *specific* production for the spellings a reader would look up (the `%`
    /// and bare `is` omissions were exactly that). The completeness set is
    /// [`lexer_operator_spellings`], not this table, so a new punctuation
    /// operator cannot escape the guard by being absent here too.
    const PARSER_OPERATORS: &[(&str, &str)] = &[
        ("+", "add_op"),
        ("-", "sub_op"),
        ("*", "mul_op"),
        ("/", "div_op"),
        ("%", "mod_op"),
        ("mod", "mod_op"),
        ("is", "eq_op"),
        ("is equal to", "eq_op"),
        ("==", "eq_op"),
        ("=", "eq_op"),
        ("is not", "neq_op"),
        ("!=", "neq_op"),
        ("<", "lt_op"),
        ("is less than", "lt_op"),
        ("<=", "lte_op"),
        ("is less than or equal to", "lte_op"),
        (">", "gt_op"),
        ("is greater than", "gt_op"),
        (">=", "gte_op"),
        ("is greater than or equal to", "gte_op"),
        ("and", "and_op"),
        ("or", "or_op"),
        ("not", "not_op"),
        ("!", "not_op"),
        ("is in", "in_op"),
        ("in", "for_statement"),
        ("has", "has_op"),
        ("of", "of_op"),
        ("to", "to_op"),
    ];

    /// Whether a lexer token kind is an operator rather than a delimiter,
    /// literal or keyword. The lexer is the source of the accepted spelling
    /// set for punctuation; this is the class of tokens that must be written
    /// down as an operator spelling somewhere in the grammar.
    fn is_operator_token(kind: &TokenKind) -> bool {
        matches!(
            kind,
            TokenKind::Plus
                | TokenKind::Minus
                | TokenKind::Star
                | TokenKind::Slash
                | TokenKind::Mod
                | TokenKind::Equal
                | TokenKind::NotEqual
                | TokenKind::Less
                | TokenKind::LessEqual
                | TokenKind::Greater
                | TokenKind::GreaterEqual
                | TokenKind::Not
        )
    }

    /// Every punctuation spelling the lexer turns into a single operator token.
    ///
    /// The candidates are generated from the printable, non-alphanumeric ASCII
    /// characters and every one- and two-character combination of them; a
    /// spelling counts only when it lexes to exactly one non-`Eof` token of an
    /// operator kind. Nothing here is a hand-written operator list, so adding a
    /// punctuation operator to the lexer and the parser but not the grammar
    /// fails [`undocumented_tokens`] instead of passing silently.
    fn lexer_operator_spellings() -> Vec<String> {
        let alphabet: Vec<char> = (b'!'..=b'~')
            .map(|byte| byte as char)
            .filter(|c| !c.is_ascii_alphanumeric())
            .collect();
        let mut candidates: Vec<String> = alphabet.iter().map(|c| c.to_string()).collect();
        for first in &alphabet {
            for second in &alphabet {
                candidates.push(format!("{}{}", first, second));
            }
        }

        let mut spellings = Vec::new();
        for candidate in candidates {
            let Ok(tokens) = Lexer::tokenize(&candidate) else {
                continue;
            };
            let mut significant = tokens.iter().filter(|token| token.kind != TokenKind::Eof);
            let Some(token) = significant.next() else {
                continue;
            };
            if significant.next().is_some() || !is_operator_token(&token.kind) {
                continue;
            }
            if !spellings.contains(&candidate) {
                spellings.push(candidate);
            }
        }

        spellings.sort();
        spellings
    }

    /// The parser-accepted operators and lexer keywords that no production
    /// writes down, so the documentation cannot under-describe the language.
    fn undocumented_tokens(document: &str) -> Vec<String> {
        let productions = documented_productions(document);
        let documented: Vec<&str> = productions
            .iter()
            .flat_map(|production| exercised_literals(&production.rhs))
            .collect();
        let mut problems = Vec::new();

        for keyword in Lexer::keywords() {
            if !documented.contains(keyword) {
                problems.push(format!(
                    "the lexer keyword `{}` is not written in any production",
                    keyword
                ));
            }
        }

        for spelling in lexer_operator_spellings() {
            if !documented.contains(&spelling.as_str()) {
                problems.push(format!(
                    "the lexer reads `{}` as an operator but no production documents it",
                    spelling
                ));
            }
        }

        for (spelling, production_name) in PARSER_OPERATORS {
            let written = productions.iter().any(|production| {
                production.name == *production_name
                    && exercised_literals(&production.rhs).contains(spelling)
            });
            if !written {
                problems.push(format!(
                    "the front end reads `{}` but no `{}` production documents it",
                    spelling, production_name
                ));
            }
        }

        problems
    }

    /// The expression production that must compose each operator production.
    ///
    /// A spelling belongs to one operator production (§1.5), and the expression
    /// grammar above must reference that production rather than restating a
    /// subset of its spellings. This is the direction that let bare `is` go
    /// missing from `comparison`: `eq_op` documented it, nothing referenced
    /// `eq_op`, and the literal scan was satisfied by the orphaned production.
    const EXPRESSION_OPERATOR_CONSUMERS: &[(&str, &str)] = &[
        ("add_op", "additive"),
        ("sub_op", "additive"),
        ("mul_op", "multiplicative"),
        ("div_op", "multiplicative"),
        ("mod_op", "multiplicative"),
        ("eq_op", "comparison"),
        ("neq_op", "comparison"),
        ("lt_op", "comparison"),
        ("lte_op", "comparison"),
        ("gt_op", "comparison"),
        ("gte_op", "comparison"),
        ("in_op", "comparison"),
        ("and_op", "logical_and"),
        ("or_op", "logical_or"),
        ("not_op", "prefix"),
    ];

    /// Every operator production an expression production must compose, and
    /// every accepted spelling of that operator that the expression production
    /// must accept in one of its own samples.
    fn operator_composition_problems(document: &str, specs: &[Spec]) -> Vec<String> {
        let productions = documented_productions(document);
        let spellings = documented_operator_spellings(&productions);
        let mut problems = Vec::new();

        for (operator, consumer) in EXPRESSION_OPERATOR_CONSUMERS {
            let Some(operator_production) = productions
                .iter()
                .find(|production| production.name == *operator)
            else {
                problems.push(format!(
                    "the expression operator `{}` has no production in docs/GRAMMAR.md",
                    operator
                ));
                continue;
            };
            let Some(operator_spec) = specs.iter().find(|spec| spec.name == *operator) else {
                problems.push(format!(
                    "the expression operator `{}` has no conformance entry",
                    operator
                ));
                continue;
            };
            let Some(consumer_spec) = specs.iter().find(|spec| spec.name == *consumer) else {
                problems.push(format!(
                    "`{}` consumes `{}` but has no conformance entry",
                    consumer, operator
                ));
                continue;
            };

            let consumers: Vec<&Production> = productions
                .iter()
                .filter(|production| production.name == *consumer)
                .collect();
            if consumers.is_empty() {
                problems.push(format!(
                    "`{}` consumes `{}` but has no production in docs/GRAMMAR.md",
                    consumer, operator
                ));
                continue;
            }

            let composed = consumers.iter().any(|production| {
                nonterminal_references(&production.rhs)
                    .iter()
                    .any(|reference| reference == operator)
            });
            if !composed {
                problems.push(format!(
                    "`{}` does not reference the `{}` production, so it restates or drops the \
                 operator's spellings instead of composing them",
                    consumer, operator
                ));
            }

            for literal in exercised_literals(&operator_production.rhs) {
                let accepted_literal = operator_spec
                    .accepted
                    .iter()
                    .any(|sample| sample_uses_operator_spelling(sample, literal, &spellings));
                if !accepted_literal {
                    // A refused or partial spelling is accounted for by the
                    // operator's own note; the consumer cannot accept it.
                    continue;
                }
                let consumer_accepts = consumer_spec
                    .accepted
                    .iter()
                    .any(|sample| sample_uses_operator_spelling(sample, literal, &spellings));
                if !consumer_accepts {
                    problems.push(format!(
                        "`{}` documents `'{}'` in `{}` but the `{}` expression production never \
                     accepts that spelling",
                        operator, literal, operator, consumer
                    ));
                }
            }
        }

        problems
    }

    /// Every quoted literal in a right-hand side that a sample has to exercise.
    ///
    /// A word of two or more characters is checked wherever it appears
    /// (`'record'`, `'give back'`, `'extends'`), so a production cannot list a
    /// word the parser does not read. At the top level every quoted literal is
    /// checked, including a single punctuation mark (`'{'`, `'+'`, `'|'`), which
    /// is where an alternative spelling lives. A single-letter word inside a
    /// grouping (`'e'` in `exponent`, `'n'` in `escape`) is not a token a sample
    /// can be expected to name on its own, and a range endpoint (`'a'..'z'`) is
    /// not a token at all.
    fn quoted_literals(rhs: &str) -> Vec<(usize, &str)> {
        let bytes = rhs.as_bytes();
        let mut out = Vec::new();
        let mut depth = 0i32;
        let mut i = 0;

        while i < bytes.len() {
            match bytes[i] {
                b'(' | b'[' | b'{' => {
                    depth += 1;
                    i += 1;
                    continue;
                }
                b')' | b']' | b'}' => {
                    depth -= 1;
                    i += 1;
                    continue;
                }
                b'\'' => {}
                _ => {
                    i += 1;
                    continue;
                }
            }

            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end] != b'\'' {
                end += 1;
            }
            if end >= bytes.len() {
                break;
            }

            let literal = &rhs[start..end];
            let before = rhs[..i].trim_end();
            let after = rhs[end + 1..].trim_start();
            let is_range = before.ends_with("..") || after.starts_with("..");
            let is_multi_word = literal.chars().filter(|c| c.is_alphabetic()).count() > 1;

            if !literal.is_empty()
                && !literal.contains('\\')
                && !is_range
                && (is_multi_word || depth == 0)
            {
                out.push((start, literal));
            }

            i = end + 1;
        }

        out
    }

    fn exercised_literals(rhs: &str) -> Vec<&str> {
        quoted_literals(rhs)
            .into_iter()
            .map(|(_, literal)| literal)
            .collect()
    }

    /// The top-level `|` alternatives of a right-hand side, as byte ranges.
    fn top_level_alternatives(rhs: &str) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut depth = 0i32;
        let mut in_quote = false;
        let mut start = 0usize;

        for (index, c) in rhs.char_indices() {
            if c == '\'' {
                in_quote = !in_quote;
                continue;
            }
            if in_quote {
                continue;
            }

            match c {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                '|' if depth == 0 => {
                    out.push((start, index));
                    start = index + c.len_utf8();
                }
                _ => {}
            }
        }

        out.push((start, rhs.len()));
        out
    }

    /// Whether a slice writes `type_expression` outside any bracketed group.
    fn mentions_type_at_top_level(text: &str) -> bool {
        let mut depth = 0i32;
        let mut in_quote = false;

        for (index, c) in text.char_indices() {
            if c == '\'' {
                in_quote = !in_quote;
                continue;
            }
            if in_quote {
                continue;
            }

            match c {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                _ if depth == 0 && text[index..].starts_with("type_expression") => return true,
                _ => {}
            }
        }

        false
    }

    /// The byte ranges of a right-hand side that spell an annotated form: a
    /// bracketed group that mentions `type_expression`, and a top-level
    /// alternative that mentions it outside any group. Only a literal in one of
    /// these ranges may be pinned by a refused sample alone on a production whose
    /// note names an annotated form; every other literal is still a token of the
    /// parsed form and must be accepted.
    fn annotated_spans(rhs: &str) -> Vec<(usize, usize)> {
        let mut spans = Vec::new();
        let mut stack = Vec::new();
        let mut in_quote = false;

        for (index, c) in rhs.char_indices() {
            if c == '\'' {
                in_quote = !in_quote;
                continue;
            }
            if in_quote {
                continue;
            }

            match c {
                '(' | '[' | '{' => stack.push(index),
                ')' | ']' | '}' => {
                    if let Some(start) = stack.pop() {
                        if rhs[start..index].contains("type_expression") {
                            spans.push((start, index + c.len_utf8()));
                        }
                    }
                }
                _ => {}
            }
        }

        for (start, end) in top_level_alternatives(rhs) {
            if mentions_type_at_top_level(&rhs[start..end]) {
                spans.push((start, end));
            }
        }

        spans
    }

    /// The quoted literals that sit inside an annotated form of a production.
    fn annotated_literals(rhs: &str) -> Vec<&str> {
        let spans = annotated_spans(rhs);

        quoted_literals(rhs)
            .into_iter()
            .filter(|(start, _)| {
                spans
                    .iter()
                    .any(|&(span_start, span_end)| *start >= span_start && *start < span_end)
            })
            .map(|(_, literal)| literal)
            .collect()
    }

    /// The literals that are an entire top-level alternative of a right-hand
    /// side (`'+'`, `'is not'`, `'!='`). A literal inside a larger alternative
    /// is not one of these, so it cannot be dismissed as an unimplemented
    /// spelling of the whole production.
    fn standalone_alternatives(rhs: &str) -> Vec<&str> {
        let mut out = Vec::new();
        let mut depth = 0i32;
        let mut start = 0usize;
        let mut in_quote = false;

        for (index, c) in rhs.char_indices() {
            if c == '\'' {
                in_quote = !in_quote;
                continue;
            }
            if in_quote {
                continue;
            }

            match c {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' => depth -= 1,
                '|' if depth == 0 => {
                    push_standalone(&rhs[start..index], &mut out);
                    start = index + c.len_utf8();
                }
                _ => {}
            }
        }

        push_standalone(&rhs[start..], &mut out);
        out
    }

    fn push_standalone<'a>(alternative: &'a str, out: &mut Vec<&'a str>) {
        let trimmed = alternative.trim();
        if trimmed.len() < 2 || !trimmed.starts_with('\'') || !trimmed.ends_with('\'') {
            return;
        }

        let literal = &trimmed[1..trimmed.len() - 1];
        if !literal.is_empty() && !literal.contains('\'') && !literal.contains('\\') {
            out.push(literal);
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum TokenClass {
        Word,
        Operator,
    }

    fn token_class(c: char) -> Option<TokenClass> {
        if c.is_alphanumeric() || c == '_' {
            Some(TokenClass::Word)
        } else if matches!(
            c,
            '+' | '-'
                | '*'
                | '/'
                | '%'
                | '='
                | '!'
                | '<'
                | '>'
                | '&'
                | '|'
                | '^'
                | '~'
                | '?'
                | ':'
                | '.'
        ) {
            Some(TokenClass::Operator)
        } else {
            None
        }
    }

    /// Whether `sample[start..end]` sits on token boundaries for `literal`.
    fn literal_on_token_boundaries(sample: &str, start: usize, end: usize, literal: &str) -> bool {
        let Some(first) = literal.chars().next() else {
            return false;
        };
        let last = literal.chars().last().unwrap_or(first);
        let before = sample[..start].chars().next_back();
        let after = sample[end..].chars().next();

        let left_ok = match token_class(first) {
            Some(class) => before.is_none_or(|c| token_class(c) != Some(class)),
            None => true,
        };
        let right_ok = match token_class(last) {
            Some(class) => after.is_none_or(|c| token_class(c) != Some(class)),
            None => true,
        };

        left_ok && right_ok
    }

    /// Whether `sample` uses exactly `literal` as an operator, rather than as
    /// the start of a longer operator spelling such as `is` in `is not` or
    /// `is in`.
    ///
    /// The candidate spellings are matched longest first: an occurrence of
    /// `literal` on token boundaries is shadowed when a longer spelling that
    /// starts with it also matches at the same position. Free-text containment
    /// alone would let a longer operator stand in for a shorter one.
    fn sample_uses_operator_spelling(sample: &str, literal: &str, spellings: &[String]) -> bool {
        let mut search_from = 0;
        while let Some(offset) = sample[search_from..].find(literal) {
            let start = search_from + offset;
            let end = start + literal.len();

            if literal_on_token_boundaries(sample, start, end, literal) {
                let shadowed = spellings.iter().any(|spelling| {
                    spelling.len() > literal.len()
                        && spelling.starts_with(literal)
                        && sample[start..].starts_with(spelling.as_str())
                        && literal_on_token_boundaries(
                            sample,
                            start,
                            start + spelling.len(),
                            spelling,
                        )
                });
                if !shadowed {
                    return true;
                }
            }

            let step = sample[start..].chars().next().map_or(1, char::len_utf8);
            search_from = start + step;
        }

        false
    }

    /// Every operator spelling the document's expression productions accept,
    /// longest first so a shorter spelling can tell it is being shadowed.
    fn documented_operator_spellings(productions: &[Production]) -> Vec<String> {
        let mut spellings: Vec<String> = productions
            .iter()
            .filter(|production| {
                EXPRESSION_OPERATOR_CONSUMERS
                    .iter()
                    .any(|(operator, _)| production.name == *operator)
            })
            .flat_map(|production| exercised_literals(&production.rhs))
            .map(str::to_string)
            .collect();
        spellings.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        spellings.dedup();
        spellings
    }

    fn flush(
        out: &mut Vec<Production>,
        section: &str,
        section_preamble: &str,
        local_context: &str,
        current: &mut Option<(String, String)>,
    ) {
        if let Some((name, rhs)) = current.take() {
            out.push(Production {
                section: section.to_string(),
                section_preamble: section_preamble.to_string(),
                local_context: local_context.to_string(),
                name,
                rhs: normalize(&rhs),
            });
        }
    }

    /// Every EBNF production in every fenced block of `document`.
    fn documented_productions(document: &str) -> Vec<Production> {
        let mut out = Vec::new();
        let mut section = String::new();
        let mut section_preamble = String::new();
        let mut preamble_done = false;
        let mut in_fence = false;
        let mut local_context = String::new();
        let mut current: Option<(String, String)> = None;

        for line in document.lines() {
            if !in_fence && line.starts_with('#') {
                flush(
                    &mut out,
                    &section,
                    &section_preamble,
                    &local_context,
                    &mut current,
                );
                section = line.trim().to_string();
                section_preamble.clear();
                preamble_done = false;
                in_fence = false;
                local_context.clear();
                continue;
            }

            if line.trim_start().starts_with("```") {
                flush(
                    &mut out,
                    &section,
                    &section_preamble,
                    &local_context,
                    &mut current,
                );
                in_fence = !in_fence;
                if in_fence {
                    preamble_done = true;
                }
                local_context.clear();
                continue;
            }

            if !in_fence {
                if !preamble_done {
                    section_preamble.push_str(line);
                    section_preamble.push('\n');
                }
                continue;
            }

            if let Some((name, rhs)) = production_start(line) {
                let had_current = current.is_some();
                flush(
                    &mut out,
                    &section,
                    &section_preamble,
                    &local_context,
                    &mut current,
                );
                if had_current {
                    local_context.clear();
                }
                current = Some((name, rhs));
            } else if current.is_some() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    flush(
                        &mut out,
                        &section,
                        &section_preamble,
                        &local_context,
                        &mut current,
                    );
                    local_context.clear();
                } else if trimmed.starts_with("//") {
                    flush(
                        &mut out,
                        &section,
                        &section_preamble,
                        &local_context,
                        &mut current,
                    );
                    local_context.clear();
                    local_context.push_str(line);
                    local_context.push('\n');
                } else if let Some((_, rhs)) = current.as_mut() {
                    let continuation = strip_comment(trimmed).trim();
                    if !continuation.is_empty() {
                        rhs.push(' ');
                        rhs.push_str(continuation);
                    }
                    for spelling in trailing_comment_spellings(trimmed) {
                        rhs.push_str(" '");
                        rhs.push_str(&spelling);
                        rhs.push('\'');
                    }
                }
            } else {
                local_context.push_str(line);
                local_context.push('\n');
            }
        }

        flush(
            &mut out,
            &section,
            &section_preamble,
            &local_context,
            &mut current,
        );
        out
    }

    // ---------------------------------------------------------------------------
    // Checking the table against the document and the front end
    // ---------------------------------------------------------------------------

    fn spec_matches(spec: &Spec, production: &Production) -> bool {
        spec.name == production.name.as_str() && production.rhs.contains(spec.rhs_contains)
    }

    /// Lexes, parses and analyzes `source`, returning `Err` when the front end
    /// refuses it. Accepted samples clear the same full front end that refused
    /// samples go through, so a sample that parses but is refused by the
    /// analyzer cannot be counted as exercised.
    fn parses(source: &str) -> Result<(), Error> {
        refused(source)
    }

    /// Lexes, parses and analyzes `source`, returning `Err` when the front end
    /// refuses it. The front end rather than the parser alone, because an annotated
    /// `function_decl` is read as two expressions and refused by the analyzer; the
    /// existing `tests/type_annotation_test.rs` draws the same line.
    fn refused(source: &str) -> Result<(), Error> {
        let tokens = Lexer::tokenize(source)?;
        let ast = redblue::parser::parse(tokens)?;
        redblue::analyzer::analyze(&ast)?;
        Ok(())
    }

    /// The front end for an accepted sample. A production other than
    /// `last_value` is analyzed as a standalone program; `last_value` is the
    /// session's `$_`, so its sample runs through the session front end with
    /// that name bound, exactly as a REPL line would.
    fn accepted(source: &str, production: &str) -> Result<(), Error> {
        if production != "last_value" {
            return refused(source);
        }

        let tokens = Lexer::tokenize(source)?;
        let ast = redblue::parser::parse(tokens)?;
        redblue::analyzer::analyze_with_bound_names(&ast, &["$_".to_string()])?;
        Ok(())
    }

    /// Every disagreement between `document`, [`SPECS`] and the built front end.
    fn problems(document: &str, specs: &[Spec]) -> Vec<String> {
        let productions = documented_productions(document);
        let spellings = documented_operator_spellings(&productions);
        let mut problems = Vec::new();

        for production in &productions {
            let matches: Vec<&Spec> = specs
                .iter()
                .filter(|spec| spec_matches(spec, production))
                .collect();

            if matches.len() != 1 {
                problems.push(format!(
                    "`{} = {}` in {} is matched by {} conformance entries; it needs exactly one",
                    production.name,
                    production.rhs,
                    production.section,
                    matches.len()
                ));
                continue;
            }

            let spec = matches[0];
            let marked = production.marked_not_implemented();

            match spec.kind {
                Kind::NotImplemented => {
                    if !marked {
                        problems.push(format!(
                            "`{}` is Not Implemented in the conformance table, but {} does not \
                         carry a Not Implemented note",
                            production.name, production.section
                        ));
                    }
                    if spec.refused.is_empty() {
                        problems.push(format!(
                            "`{}` is Not Implemented but has no refused sample",
                            production.name
                        ));
                    }
                    if !spec.accepted.is_empty() {
                        problems.push(format!(
                            "`{}` is Not Implemented but carries accepted sample(s); every \
                         sample must be refused",
                            production.name
                        ));
                    }
                }
                Kind::Parses => {
                    if spec.accepted.is_empty() {
                        problems.push(format!(
                            "`{}` is documented as parsing but has no accepted sample",
                            production.name
                        ));
                    }
                    if marked && spec.refused.is_empty() {
                        problems.push(format!(
                            "`{}` carries a Not Implemented note in {} but the conformance table \
                         has no refused sample for it",
                            production.name, production.section
                        ));
                    }
                    if production.blanket_not_implemented() {
                        if let Some(source) = spec
                            .accepted
                            .iter()
                            .find(|source| accepted(source, &production.name).is_ok())
                        {
                            problems.push(format!(
                                "`{}` carries a blanket Not Implemented note in {} but this \
                             accepted sample parses:\n  {:?}",
                                production.name, production.section, source
                            ));
                        }
                    }
                }
            }

            for source in spec.accepted {
                if let Err(error) = accepted(source, &production.name) {
                    problems.push(format!(
                        "`{}` is documented as parsing but this sample is refused: {}\n  {:?}",
                        production.name, error, source
                    ));
                }
            }

            for source in spec.refused {
                if refused(source).is_err() {
                    continue;
                }
                problems.push(format!(
                    "`{}` is documented as Not Implemented but this sample is accepted:\n  {:?}",
                    production.name, source
                ));
            }

            // §1.3's keyword table is pinned word by word by the tests above;
            // every other production's documented literals must each be
            // exercised by a sample, and a token inside a parsed production
            // cannot be pinned only by a refusal.
            if production.name != "keywords" {
                let standalone = standalone_alternatives(&production.rhs);
                let annotated = annotated_literals(&production.rhs);
                let partial_note = production.has_partial_note();
                let noted = if partial_note {
                    production.noted_literals()
                } else {
                    Vec::new()
                };

                for literal in exercised_literals(&production.rhs) {
                    let accepted_uses = spec
                        .accepted
                        .iter()
                        .any(|sample| sample_uses_operator_spelling(sample, literal, &spellings));
                    let refused_uses = spec
                        .refused
                        .iter()
                        .any(|sample| sample_uses_operator_spelling(sample, literal, &spellings));
                    let is_standalone = standalone.contains(&literal);
                    let note_names_literal =
                        annotated.contains(&literal) || noted.contains(&literal);

                    if !accepted_uses && !refused_uses {
                        problems.push(format!(
                            "`{}` documents the literal `'{}'` in {} but no sample exercises it",
                            production.name, literal, production.section
                        ));
                    } else if !accepted_uses
                        && spec.kind == Kind::Parses
                        && !(partial_note && note_names_literal)
                    {
                        if is_standalone {
                            problems.push(format!(
                                "`{}` documents the alternative `'{}'` in {} but no accepted \
                             sample reads it and its Not Implemented note does not name it",
                                production.name, literal, production.section
                            ));
                        } else {
                            problems.push(format!(
                                "`{}` documents the literal `'{}'` in {} but only a refused \
                             sample exercises it; a token inside a parsed production must be \
                             accepted",
                                production.name, literal, production.section
                            ));
                        }
                    }
                }
            }
        }

        for spec in specs {
            if !productions
                .iter()
                .any(|production| spec_matches(spec, production))
            {
                problems.push(format!(
                    "the conformance entry for `{}` (matching `{}`) names no production in the \
                 document",
                    spec.name, spec.rhs_contains
                ));
            }
        }

        problems.extend(operator_composition_problems(document, specs));

        problems
    }

    // ---------------------------------------------------------------------------
    // Tests
    // ---------------------------------------------------------------------------

    #[test]
    fn every_grammar_production_has_a_sample_or_a_not_implemented_marker() {
        let productions = documented_productions(GRAMMAR);
        let candidates = production_candidates(GRAMMAR);
        assert!(
            productions.len() >= 80,
            "the grammar parser found only {} productions; it should find every EBNF rule in \
         docs/GRAMMAR.md",
            productions.len()
        );
        assert_eq!(
            productions.len(),
            candidates.len(),
            "the grammar parser read {} of the {} production-looking lines in docs/GRAMMAR.md; \
         a line it does not recognize would otherwise be dropped without a conformance entry:\n{}",
            productions.len(),
            candidates.len(),
            candidates.join("\n")
        );

        let problems = problems(GRAMMAR, SPECS);
        assert!(
            problems.is_empty(),
            "{} grammar conformance problem(s):\n{}",
            problems.len(),
            problems.join("\n")
        );
    }

    #[test]
    fn every_parser_operator_and_keyword_is_documented() {
        let problems = undocumented_tokens(GRAMMAR);
        assert!(
            problems.is_empty(),
            "{} token(s) the front end accepts are missing from docs/GRAMMAR.md:\n{}",
            problems.len(),
            problems.join("\n")
        );
    }

    #[test]
    fn every_production_reference_resolves() {
        let unresolved = unresolved_references(GRAMMAR);
        assert!(
            unresolved.is_empty(),
            "docs/GRAMMAR.md references nonterminal(s) with no production and no external note: \
         {:?}",
            unresolved
        );
    }

    #[test]
    fn edge_an_accepted_operator_missing_from_its_production_is_reported() {
        let doctored = GRAMMAR.replace("mod_op       = 'mod' | '%'", "mod_op       = 'mod'");
        assert_ne!(
            doctored, GRAMMAR,
            "the mod_op production the negative case edits must still be in the document"
        );

        let problems = undocumented_tokens(&doctored);
        assert!(
            problems.iter().any(|problem| problem.contains('`')
                && problem.contains('%')
                && problem.contains("mod_op")),
            "an operator the front end accepts but the document omits must be reported, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_missing_bare_is_spelling_is_reported() {
        let doctored = GRAMMAR.replace(
            "eq_op        = 'is' | 'is equal to' | '==' | '='",
            "eq_op        = 'is equal to' | '==' | '='",
        );
        assert_ne!(
            doctored, GRAMMAR,
            "the eq_op production the negative case edits must still be in the document"
        );

        let problems = undocumented_tokens(&doctored);
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("`is`") && problem.contains("eq_op")),
            "bare `is`, which the front end accepts, must be required in `eq_op`, got: {:?}",
            problems
        );
    }

    #[test]
    fn every_expression_operator_is_composed_by_its_expression_production() {
        let problems = operator_composition_problems(GRAMMAR, SPECS);
        assert!(
            problems.is_empty(),
            "{} expression operator(s) are not composed by the expression production that \
         consumes them:\n{}",
            problems.len(),
            problems.join("\n")
        );
    }

    #[test]
    fn edge_an_operator_production_not_composed_by_its_expression_is_reported() {
        let doctored = GRAMMAR.replace(
            "                 | comparison eq_op additive            // equality\n",
            "                 | comparison 'is equal to' additive    // equality\n",
        );
        assert_ne!(
            doctored, GRAMMAR,
            "the comparison production the negative case edits must still be in the document"
        );

        let problems = operator_composition_problems(&doctored, SPECS);
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("comparison") && problem.contains("eq_op")),
            "an expression production that stops referencing its operator production must be \
         reported, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_composed_comparison_operator_without_an_operand_is_refused() {
        for source in ["say 1 is\n", "say 1 <\n", "say 1 is in\n"] {
            assert!(
                parses(source).is_err(),
                "a comparison operator must take its right-hand additive operand, but this \
             sample parsed:\n  {:?}",
                source
            );
        }
    }

    #[test]
    fn edge_an_expression_production_that_drops_an_accepted_operator_spelling_is_reported() {
        let mut specs = cloned_specs();
        let comparison = specs
            .iter_mut()
            .find(|spec| spec.name == "comparison")
            .expect("the comparison conformance entry must still exist");
        comparison.accepted = &["say 1 == 1\n"];

        let problems = operator_composition_problems(GRAMMAR, &specs);
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("eq_op") && problem.contains("'is'")),
            "an expression production whose samples no longer accept a spelling its operator \
         production documents must be reported, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_bare_is_masked_by_longer_operators_is_reported() {
        let mut specs = cloned_specs();
        let comparison = specs
            .iter_mut()
            .find(|spec| spec.name == "comparison")
            .expect("the comparison conformance entry must still exist");
        comparison.accepted = &["say 1 is not 2\n"];

        let problems = operator_composition_problems(GRAMMAR, &specs);
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("eq_op") && problem.contains("'is'")),
            "a sample that only spells `is` inside `is not` must not stand in for the bare `is` \
         spelling, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_refused_trailing_comment_spelling_is_reported() {
        let doctored = GRAMMAR.replace(
            "                 | logical_and and_op comparison\n",
            "                 | logical_and and_op comparison       // &&\n",
        );
        assert_ne!(
            doctored, GRAMMAR,
            "the logical_and production the negative case edits must still be in the document"
        );

        let problems = problems(&doctored, SPECS);
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("logical_and") && problem.contains("'&&'")),
            "a trailing `//` spelling no sample exercises must be reported rather than stripped, \
         got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_an_undefined_nonterminal_in_a_production_is_reported() {
        let doctored =
            GRAMMAR.replace("logical_and      = comparison", "logical_and      = wibble");
        assert_ne!(
            doctored, GRAMMAR,
            "the logical_and production the negative case edits must still be in the document"
        );

        let unresolved = unresolved_references(&doctored);
        assert!(
            unresolved.contains(&"wibble".to_string()),
            "a nonterminal with no production must be reported, got: {:?}",
            unresolved
        );
    }

    #[test]
    fn edge_every_not_implemented_production_is_refused() {
        let productions = documented_productions(GRAMMAR);
        let mut checked = 0;

        for spec in SPECS
            .iter()
            .filter(|spec| spec.kind == Kind::NotImplemented)
        {
            let production = productions
                .iter()
                .find(|production| spec_matches(spec, production))
                .unwrap_or_else(|| {
                    panic!(
                        "the Not Implemented entry for `{}` names no production",
                        spec.name
                    )
                });

            assert!(
                production.marked_not_implemented(),
                "`{}` is Not Implemented in the table but {} does not say so",
                spec.name,
                production.section
            );

            for source in spec.refused {
                assert!(
                    refused(source).is_err(),
                    "`{}` is marked Not Implemented in {} but the front end accepts:\n{}",
                    spec.name,
                    production.section,
                    source
                );
                checked += 1;
            }
        }

        assert_eq!(
            checked, 25,
            "checked {} Not Implemented sample(s); the conformance table carries 25, so the \
         report's evidence line must say 25",
            checked
        );
    }

    #[test]
    fn edge_a_new_production_without_a_sample_or_marker_is_reported() {
        let doctored = GRAMMAR.replace(
            "### 1.2 Identifiers\n",
            "### 1.2 Identifiers\n\n```\nwibble = 'wibble'\n```\n",
        );
        assert_ne!(
            doctored, GRAMMAR,
            "the insertion point for the negative case must still exist"
        );

        let problems = problems(&doctored, SPECS);
        assert!(
            problems.iter().any(|problem| problem.contains("wibble")),
            "a production with no conformance entry must be reported, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_not_implemented_marker_on_a_production_that_parses_is_reported() {
        let doctored = GRAMMAR.replace(
            "// Arithmetic\nadd_op       = '+'",
            "// NOT IMPLEMENTED\nadd_op       = '+'",
        );
        assert_ne!(
            doctored, GRAMMAR,
            "the production the negative case marks must still be in the document"
        );

        // Give the entry a refused sample so the "no refused sample" branch is
        // silent; the blanket marker is then the only source of a report.
        let mut specs = cloned_specs();
        let entry = specs
            .iter_mut()
            .find(|spec| spec.name == "add_op")
            .expect("the add_op conformance entry must still exist");
        entry.refused = &["say 1 +\n"];

        let problems = problems(&doctored, &specs);
        assert!(
            problems.iter().any(|problem| {
                problem.contains("add_op")
                    && problem.contains("blanket Not Implemented")
                    && problem.contains("accepted sample")
            }),
            "a Not Implemented marker on a production that parses must be reported as a blanket \
         marker, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_not_implemented_entry_whose_production_parses_is_reported() {
        let mut specs: Vec<Spec> = SPECS
            .iter()
            .map(|spec| Spec {
                name: spec.name,
                rhs_contains: spec.rhs_contains,
                kind: spec.kind,
                accepted: spec.accepted,
                refused: spec.refused,
            })
            .collect();

        let entry = specs
            .iter_mut()
            .find(|spec| spec.name == "add_op")
            .expect("the add_op conformance entry must still exist");
        entry.kind = Kind::NotImplemented;
        entry.refused = &["say 1 +\n"];

        let doctored = GRAMMAR.replace(
            "// Arithmetic\nadd_op       = '+'",
            "// NOT IMPLEMENTED\nadd_op       = '+'",
        );
        assert_ne!(
            doctored, GRAMMAR,
            "the production the negative case marks must still be in the document"
        );

        let problems = problems(&doctored, &specs);
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("add_op") && problem.contains("accepted")),
            "a Not Implemented entry whose production parses must be reported, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_blanket_not_implemented_marker_with_a_refused_alternative_is_reported() {
        let doctored = GRAMMAR.replace(
            "neq_op       = 'is not'",
            "// NOT IMPLEMENTED\nneq_op       = 'is not'",
        );
        assert_ne!(
            doctored, GRAMMAR,
            "the production the negative case marks must still be in the document"
        );

        let problems = problems(&doctored, SPECS);
        assert!(
            problems.iter().any(|problem| {
                problem.contains("neq_op")
                    && problem.contains("blanket Not Implemented")
                    && problem.contains("accepted sample")
            }),
            "a blanket Not Implemented marker on a production whose accepted samples parse \
         must be reported even when it also has a refused alternative, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_stale_marker_that_merely_says_both_forms_is_reported() {
        let doctored = GRAMMAR.replace(
            "// Arithmetic\nadd_op       = '+'",
            "// NOT IMPLEMENTED: both forms are refused\nadd_op       = '+'",
        );
        assert_ne!(
            doctored, GRAMMAR,
            "the production the negative case marks must still be in the document"
        );

        let problems = problems(&doctored, SPECS);
        assert!(
            problems.iter().any(|problem| {
                problem.contains("add_op")
                    && problem.contains("blanket Not Implemented")
                    && problem.contains("accepted sample")
            }),
            "a stale marker that uses the words `both forms` without naming the form it refuses \
         must still be reported as a blanket marker, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_marker_that_says_in_both_forms_with_both_samples_is_reported() {
        let doctored = GRAMMAR.replace(
            "neq_op       = 'is not'",
            "// NOT IMPLEMENTED in both forms\nneq_op       = 'is not'",
        );
        assert_ne!(
            doctored, GRAMMAR,
            "the production the negative case marks must still be in the document"
        );

        let problems = problems(&doctored, SPECS);
        assert!(
            problems.iter().any(|problem| {
                problem.contains("neq_op")
                    && problem.contains("blanket Not Implemented")
                    && problem.contains("accepted sample")
            }),
            "a marker that says `in both forms` must not be treated as a partial note when the \
         entry pins both an accepted and a refused sample, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_record_prefix_restored_to_the_document_is_reported() {
        let doctored = GRAMMAR.replace(
            "record_literal     = '{' [ property { ',' property } ] '}'",
            "record_literal     = 'record' '{' [ property { ',' property } ] '}'",
        );
        assert_ne!(
            doctored, GRAMMAR,
            "the record literal production must still be in the document"
        );

        let problems = problems(&doctored, SPECS);
        assert!(
            problems.iter().any(|problem| {
                problem.contains("record_literal") && problem.contains("'record'")
            }),
            "a restored `record` prefix that no accepted sample reads must be reported, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_production_the_parser_does_not_recognize_is_reported() {
        let doctored = GRAMMAR.replace(
            "### 1.2 Identifiers\n",
            "### 1.2 Identifiers\n\n```\nWibble = 'wibble'\n```\n",
        );
        assert_ne!(
            doctored, GRAMMAR,
            "the insertion point for the negative case must still exist"
        );

        let productions = documented_productions(&doctored);
        let candidates = production_candidates(&doctored);
        assert!(
            candidates.iter().any(|line| line.contains("Wibble")),
            "the candidate scan must see the production spelling the grammar parser drops"
        );
        assert_ne!(
            productions.len(),
            candidates.len(),
            "a production written in a spelling the grammar parser does not recognize must be \
         reported rather than silently skipped"
        );
    }

    fn cloned_specs() -> Vec<Spec> {
        SPECS
            .iter()
            .map(|spec| Spec {
                name: spec.name,
                rhs_contains: spec.rhs_contains,
                kind: spec.kind,
                accepted: spec.accepted,
                refused: spec.refused,
            })
            .collect()
    }

    #[test]
    fn every_required_grammar_section_has_a_conformance_entry() {
        let productions = documented_productions(GRAMMAR);

        // The phase's definition of done names these four sections. A section
        // that loses all of its productions, or a production that stops being
        // matched by exactly one entry, is reported here rather than hiding
        // behind the whole-document count in the test above.
        for prefix in ["2.", "4.1", "4.3", "5."] {
            let in_section: Vec<&Production> = productions
                .iter()
                .filter(|production| production.section.contains(prefix))
                .collect();

            assert!(
                !in_section.is_empty(),
                "no EBNF production found under section {} in docs/GRAMMAR.md",
                prefix
            );

            for production in in_section {
                let matches = SPECS
                    .iter()
                    .filter(|spec| spec_matches(spec, production))
                    .count();
                assert_eq!(
                    matches, 1,
                    "`{}` in {} is matched by {} conformance entries; it needs exactly one",
                    production.name, production.section, matches
                );
            }
        }
    }

    const REQUIRED_GRAMMAR_SECTIONS: &[&str] = &[
        "1.1", "1.2", "1.3", "1.4", "1.5", "2.1", "3.1", "3.2", "4.1", "4.2", "4.3", "4.4", "4.5",
        "4.6", "4.7", "4.8", "4.9", "5.1", "5.2", "5.3", "5.4", "5.5", "5.6", "5.7", "5.8", "5.9",
        "5.10", "5.11", "6", "7",
    ];

    /// The number of EBNF productions each section must still write.
    ///
    /// A section can lose a production together with its `Spec` and stay
    /// non-empty: `break_statement` can disappear from §4.4 while
    /// `skip_statement` and `return_statement` remain, so `problems()` is empty
    /// (no orphan entry and no undocumented production) and the section guard
    /// above sees a section that still has productions. This count is
    /// independent of `SPECS`, so deleting both still leaves a mismatch here.
    const EXPECTED_PRODUCTION_COUNTS: &[(&str, usize)] = &[
        ("1.1", 3),
        ("1.2", 4),
        ("1.3", 1),
        ("1.4", 10),
        ("1.5", 18),
        ("2.1", 9),
        ("3.1", 3),
        ("3.2", 1),
        ("4.1", 3),
        ("4.2", 1),
        ("4.3", 8),
        ("4.4", 3),
        ("4.5", 2),
        ("4.6", 4),
        ("4.7", 2),
        ("4.8", 3),
        ("4.9", 1),
        ("5.1", 1),
        ("5.2", 1),
        ("5.3", 1),
        ("5.4", 1),
        ("5.5", 1),
        ("5.6", 1),
        ("5.7", 1),
        ("5.8", 1),
        ("5.9", 1),
        ("5.10", 1),
        ("5.11", 1),
        ("6", 1),
        ("7", 1),
    ];

    fn section_key(section: &str) -> Option<String> {
        for token in section.split_whitespace() {
            if token.starts_with(|c: char| c.is_ascii_digit()) {
                let key = token.trim_end_matches('.');
                if !key.is_empty() {
                    return Some(key.to_string());
                }
            }
        }
        None
    }

    fn missing_required_sections(productions: &[Production]) -> Vec<&'static str> {
        let present: Vec<String> = productions
            .iter()
            .filter_map(|production| section_key(&production.section))
            .collect();

        REQUIRED_GRAMMAR_SECTIONS
            .iter()
            .copied()
            .filter(|required| !present.iter().any(|key| key == required))
            .collect()
    }

    fn production_count_problems(productions: &[Production]) -> Vec<String> {
        let mut problems = Vec::new();

        for (section, expected) in EXPECTED_PRODUCTION_COUNTS {
            let actual = productions
                .iter()
                .filter(|production| section_key(&production.section).as_deref() == Some(*section))
                .count();
            if actual != *expected {
                problems.push(format!(
                    "section {} writes {} EBNF production(s); it must keep {}",
                    section, actual, expected
                ));
            }
        }

        problems
    }

    #[test]
    fn every_grammar_section_keeps_its_expected_production_count() {
        let productions = documented_productions(GRAMMAR);
        let problems = production_count_problems(&productions);
        assert!(
            problems.is_empty(),
            "{} section(s) no longer write the expected number of productions; a production \
         deleted together with its conformance entry would otherwise pass every other check:\n{}",
            problems.len(),
            problems.join("\n")
        );
    }

    #[test]
    fn every_grammar_section_with_productions_has_a_conformance_entry() {
        let productions = documented_productions(GRAMMAR);
        let missing = missing_required_sections(&productions);
        assert!(
            missing.is_empty(),
            "docs/GRAMMAR.md no longer writes a production under section(s) {:?}; deleting a \
         whole section and its conformance entries must fail the guard",
            missing
        );

        for required in REQUIRED_GRAMMAR_SECTIONS {
            let in_section: Vec<&Production> = productions
                .iter()
                .filter(|production| section_key(&production.section).as_deref() == Some(*required))
                .collect();
            assert!(
                !in_section.is_empty(),
                "no EBNF production found under section {} in docs/GRAMMAR.md",
                required
            );

            for production in in_section {
                let matches = SPECS
                    .iter()
                    .filter(|spec| spec_matches(spec, production))
                    .count();
                assert_eq!(
                    matches, 1,
                    "`{}` in {} is matched by {} conformance entries; it needs exactly one",
                    production.name, production.section, matches
                );
            }
        }
    }

    #[test]
    fn edge_a_grammar_section_deleted_with_its_conformance_entry_is_reported() {
        let start = GRAMMAR
            .find("## 6. Function Literals")
            .expect("section 6 must still be in docs/GRAMMAR.md");
        let end = GRAMMAR
            .find("## 7. Object Literals")
            .expect("section 7 must still be in docs/GRAMMAR.md");
        let doctored = format!("{}{}", &GRAMMAR[..start], &GRAMMAR[end..]);
        assert_ne!(doctored, GRAMMAR);

        let mut specs = cloned_specs();
        specs.retain(|spec| spec.name != "function_literal");
        assert!(
            problems(&doctored, &specs).is_empty(),
            "removing section 6 and its entry must leave the other checks green, otherwise this \
         negative case is testing the wrong guard"
        );

        let productions = documented_productions(&doctored);
        let missing = missing_required_sections(&productions);
        assert!(
            missing.contains(&"6"),
            "deleting a whole section and its conformance entry must be reported, got: {:?}",
            missing
        );
    }

    #[test]
    fn edge_a_production_deleted_with_its_conformance_entry_is_reported() {
        let line = "break_statement  = 'break'\n";
        let start = GRAMMAR
            .find(line)
            .expect("the break_statement production must still be in docs/GRAMMAR.md");
        let doctored = format!("{}{}", &GRAMMAR[..start], &GRAMMAR[start + line.len()..]);
        assert_ne!(doctored, GRAMMAR);

        let mut specs = cloned_specs();
        specs.retain(|spec| spec.name != "break_statement");
        assert!(
            problems(&doctored, &specs).is_empty(),
            "deleting a production with its conformance entry must leave the per-production \
         checks green, otherwise this negative case is testing the wrong guard: {:?}",
            problems(&doctored, &specs)
        );

        let productions = documented_productions(&doctored);
        let counts = production_count_problems(&productions);
        assert!(
            counts.iter().any(|problem| problem.contains("4.4")),
            "deleting a production together with its conformance entry must be reported by the \
         per-section production count, got: {:?}",
            counts
        );
    }

    #[test]
    fn edge_a_new_production_documenting_a_refused_spelling_is_reported() {
        let doctored = GRAMMAR.replace(
            "### 1.2 Identifiers\n",
            "### 1.2 Identifiers\n\n```\nwibble = 'wibble'\n```\n",
        );
        assert_ne!(
            doctored, GRAMMAR,
            "the insertion point for the negative case must still exist"
        );

        assert!(
            refused("say wibble\n").is_err(),
            "the spelling the new production documents must be refused by the front end"
        );

        let problems = problems(&doctored, SPECS);
        assert!(
            problems.iter().any(|problem| problem.contains("wibble")),
            "a production documenting a refused spelling and carrying no entry must be \
         reported, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_every_conformance_sample_matches_its_claim() {
        let mut accepted_checked = 0;
        let mut refused_checked = 0;

        for spec in SPECS {
            for source in spec.accepted {
                assert!(
                    accepted(source, spec.name).is_ok(),
                    "`{}` lists an accepted sample the front end refuses:\n{:?}",
                    spec.name,
                    source
                );
                accepted_checked += 1;
            }

            for source in spec.refused {
                assert!(
                    refused(source).is_err(),
                    "`{}` lists a refused sample the front end accepts:\n{:?}",
                    spec.name,
                    source
                );
                refused_checked += 1;
            }
        }

        assert!(
            accepted_checked >= 60,
            "only {} accepted sample(s) were checked; the table is not being read",
            accepted_checked
        );
        assert!(
            refused_checked >= 20,
            "only {} refused sample(s) were checked; the table is not being read",
            refused_checked
        );
    }

    #[test]
    fn edge_an_accepted_sample_the_parser_refuses_is_reported() {
        let mut specs = cloned_specs();
        let entry = specs
            .iter_mut()
            .find(|spec| spec.name == "add_op")
            .expect("the add_op conformance entry must still exist");
        entry.accepted = &["say 1 +\n"];

        assert!(
            parses("say 1 +\n").is_err(),
            "the replacement sample must actually be refused by the parser"
        );

        let problems = problems(GRAMMAR, &specs);
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("add_op") && problem.contains("refused")),
            "an accepted sample the parser refuses must be reported, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_an_entry_naming_no_production_is_reported() {
        let mut specs = cloned_specs();
        specs.push(Spec {
            name: "wibble",
            rhs_contains: "",
            kind: Kind::Parses,
            accepted: &["say 1\n"],
            refused: &[],
        });

        let problems = problems(GRAMMAR, &specs);
        assert!(
            problems.iter().any(
                |problem| problem.contains("wibble") && problem.contains("names no production")
            ),
            "an entry that names no production must be reported, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_not_implemented_entry_without_a_refused_sample_is_reported() {
        let mut specs = cloned_specs();
        let entry = specs
            .iter_mut()
            .find(|spec| spec.kind == Kind::NotImplemented)
            .expect("a Not Implemented conformance entry must still exist");
        entry.refused = &[];

        let problems = problems(GRAMMAR, &specs);
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("has no refused sample")),
            "a Not Implemented entry with no refused sample must be reported, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_refused_sample_the_front_end_accepts_is_reported() {
        // The other direction of the stale-marker check: a sample the table
        // claims is refused while the front end reads it. The malformed
        // addition also proves the refusal channel itself is live, so a
        // guard that quietly stopped rejecting anything cannot pass.
        assert!(
            refused("say 1 +\n").is_err(),
            "a malformed addition must be refused by the front end"
        );

        let mut specs = cloned_specs();
        let entry = specs
            .iter_mut()
            .find(|spec| spec.name == "add_op")
            .expect("the add_op conformance entry must still exist");
        entry.refused = &["say 1 + 2\n"];

        assert!(
            refused("say 1 + 2\n").is_ok(),
            "the replacement sample must actually be accepted by the front end"
        );

        let problems = problems(GRAMMAR, &specs);
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("add_op") && problem.contains("accepted")),
            "a refused sample the front end accepts must be reported, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_production_matched_by_two_entries_is_reported() {
        let mut specs = cloned_specs();
        let (name, rhs_contains, kind, accepted, refused) = specs
            .iter()
            .find(|spec| spec.name == "add_op")
            .map(|spec| {
                (
                    spec.name,
                    spec.rhs_contains,
                    spec.kind,
                    spec.accepted,
                    spec.refused,
                )
            })
            .expect("the add_op conformance entry must still exist");
        specs.push(Spec {
            name,
            rhs_contains,
            kind,
            accepted,
            refused,
        });

        let problems = problems(GRAMMAR, &specs);
        assert!(
            problems.iter().any(|problem| {
                problem.contains("add_op") && problem.contains("matched by 2 conformance entries")
            }),
            "a production matched by two entries must be reported, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_literal_documented_without_a_sample_is_reported() {
        let doctored = GRAMMAR.replace("add_op       = '+'", "add_op       = '+' | 'plus'");
        assert_ne!(
            doctored, GRAMMAR,
            "the production the negative case extends must still be in the document"
        );

        let problems = problems(&doctored, SPECS);
        assert!(
            problems.iter().any(|problem| {
                problem.contains("add_op")
                    && problem.contains("'plus'")
                    && problem.contains("no sample exercises")
            }),
            "a literal added to the document with no sample must be reported, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_bogus_token_in_a_partial_note_production_is_reported() {
        let doctored = GRAMMAR.replace("[ 'default' expression ]", "[ 'defaults' expression ]");
        assert_ne!(
            doctored, GRAMMAR,
            "the property_decl production must still be in the document"
        );

        // The refused sample contains the doctored token, so the only reason
        // it could pass is the production's partial Not Implemented note. The
        // note covers the `: type_expression` bracket, not this token.
        let mut specs = cloned_specs();
        let entry = specs
            .iter_mut()
            .find(|spec| spec.name == "property_decl")
            .expect("the property_decl conformance entry must still exist");
        entry.refused = &["object Counter\n    has count : defaults\nend\n"];

        let problems = problems(&doctored, &specs);
        assert!(
            problems.iter().any(|problem| {
                problem.contains("property_decl")
                    && problem.contains("'defaults'")
                    && problem.contains("only a refused sample")
            }),
            "a non-annotated token in a production with a partial note must not be pinned by a \
         refused sample alone, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_refused_standalone_alternative_without_a_note_is_reported() {
        let doctored = GRAMMAR.replace(
            "// NOT IMPLEMENTED (partial): the `&&` spelling is not read; write `and`.\nand_op",
            "and_op",
        );
        assert_ne!(
            doctored, GRAMMAR,
            "the and_op note the negative case removes must still be in the document"
        );

        let problems = problems(&doctored, SPECS);
        assert!(
            problems.iter().any(|problem| {
                problem.contains("and_op")
                    && problem.contains("'&&'")
                    && problem.contains("Not Implemented note does not name it")
            }),
            "a refused standalone alternative with no note naming it must be reported, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_malformed_refusal_cannot_exempt_an_implemented_spelling() {
        let mut specs = cloned_specs();
        let entry = specs
            .iter_mut()
            .find(|spec| spec.name == "neq_op")
            .expect("the neq_op conformance entry must still exist");
        entry.accepted = &["say 1 is not 2\n"];
        entry.refused = &["say 1 isnt 2\n", "say 1 != \n"];

        assert!(
            refused("say 1 != \n").is_err(),
            "the malformed inequality must be refused, so the refusal channel cannot hide it"
        );

        let problems = problems(GRAMMAR, &specs);
        assert!(
            problems.iter().any(|problem| {
                problem.contains("neq_op")
                    && problem.contains("'!='")
                    && (problem.contains("only a refused sample")
                        || problem.contains("no accepted sample reads it"))
            }),
            "an implemented spelling pinned only by a malformed refused sample must be reported, \
         got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_an_accepted_sample_the_analyzer_refuses_is_reported() {
        let source = "say missing_name\n";
        let tokens = Lexer::tokenize(source).expect("the sample must tokenize");
        assert!(
            redblue::parser::parse(tokens).is_ok(),
            "the sample must parse so only the analyzer can refuse it"
        );
        assert!(
            refused(source).is_err(),
            "the analyzer must refuse the sample so the full front end is exercised"
        );

        let mut specs = cloned_specs();
        let entry = specs
            .iter_mut()
            .find(|spec| spec.name == "add_op")
            .expect("the add_op conformance entry must still exist");
        entry.accepted = &["say missing_name\n"];

        let problems = problems(GRAMMAR, &specs);
        assert!(
            problems.iter().any(|problem| {
                problem.contains("add_op")
                    && problem.contains("documented as parsing")
                    && problem.contains("refused")
            }),
            "an accepted sample the analyzer refuses must be reported, got: {:?}",
            problems
        );
    }

    #[test]
    fn edge_a_partial_note_that_uses_different_wording_is_not_a_blanket_marker() {
        let doctored = GRAMMAR.replace(
            "// NOT IMPLEMENTED (partial) in the annotated forms. Neither `to f(x : number)` nor `to f(x of",
            "// NOT IMPLEMENTED (partial): the typed form is refused. Neither `to f(x : number)` nor `to f(x of",
        );
        assert_ne!(
            doctored, GRAMMAR,
            "the parameter note the negative case rewrites must still be in the document"
        );

        let problems = problems(&doctored, SPECS);
        assert!(
            !problems.iter().any(|problem| problem.contains("parameter")),
            "a partial note's prose must not decide whether it is a blanket marker, got: {:?}",
            problems
        );
    }
}
