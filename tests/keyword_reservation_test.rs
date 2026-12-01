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
    use redblue::lexer::Lexer;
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
    // * `Kind::Parses` — at least one sample is accepted by the front end. If the
    //   production's own note says part of it is Not Implemented, it also has a
    //   refused sample for that part, so a half-implemented production is written
    //   down honestly instead of being called working.
    // * `Kind::NotImplemented` — the production carries a Not Implemented note in
    //   the document and every sample is refused by the front end. That is the
    //   direction that keeps a marker from going stale into a lie: the day the
    //   parser starts reading the form, the refusal sample stops failing and this
    //   test goes red.
    //
    // A production with no entry, or an entry whose production no longer exists,
    // is a failure. The checked-in negative cases below prove both directions:
    // adding a production without a sample or a marker is reported, and putting a
    // Not Implemented marker on a production that parses is reported too.
    //
    // A literal alternative is not left behind either: every top-level
    // alternative that is exactly one quoted string (`'+'`, `'is not'`, `'!='`)
    // must appear in an accepted or refused sample, so a production cannot pass
    // on one spelling while another spelling it documents is refused. A refused
    // sample on a `Kind::Parses` entry pins an alternative the document still
    // lists but the front end refuses today; the day it parses, the sample stops
    // being refused and the test goes red.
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
        refused: &[],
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
        accepted: &["say 5 mod 2\n"],
        refused: &[],
    },
    Spec {
        name: "eq_op",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say 1 is equal to 1\n", "say 1 == 1\n"],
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
        accepted: &["say 1 is in [1]\n", "for each x in [1]\n    say x\nend\n"],
        refused: &[],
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
        refused: &["set x : object Person to 1\n"],
    },
    Spec {
        name: "function_type",
        rhs_contains: "",
        kind: Kind::NotImplemented,
        accepted: &[],
        refused: &["set x : function to number to 1\n"],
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
        accepted: &["import files\n"],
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
        accepted: &["for each x from 1 to 3\n    say x\nend\n"],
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
        accepted: &["object Counter\n    has count\nend\n"],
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
            "say x\n",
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
        accepted: &["say not yes\n", "say -1\n"],
        refused: &[],
    },
    // §5.4 Multiplicative Expressions
    Spec {
        name: "multiplicative",
        rhs_contains: "",
        kind: Kind::Parses,
        accepted: &["say 2 * 3\n", "say 6 / 2\n", "say 5 mod 2\n"],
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
            "say 1 is equal to 1\n",
            "say 1 is not 2\n",
            "say 1 is less than 2\n",
            "say 1 is greater than 0\n",
            "say 1 is less than or equal to 1\n",
            "say 1 is greater than or equal to 1\n",
            "say 1 is in [1]\n",
        ],
        refused: &[],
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
        accepted: &["say to (x) give back x\n"],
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

        Some((name.to_string(), rhs.trim().to_string()))
    }

    /// Collapses the whitespace of a right-hand side so a continuation line joins
    /// the line above it the same way however it is indented.
    fn normalize(rhs: &str) -> String {
        rhs.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The top-level alternatives of a right-hand side, split on `|` only where
    /// it is not inside `[ … ]`, `{ … }`, `( … )` or a quoted literal.
    fn top_level_alternatives(rhs: &str) -> Vec<&str> {
        let mut alternatives = Vec::new();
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
                    alternatives.push(rhs[start..index].trim());
                    start = index + c.len_utf8();
                }
                _ => {}
            }
        }

        alternatives.push(rhs[start..].trim());
        alternatives
    }

    /// The literal an alternative spells when it is exactly one quoted string
    /// (`'+'`, `'is not'`, `'!='`). A range (`'a'..'z'`), a multi-token form
    /// (`'give' 'back'`) or an escape (`'\n'`) is not one.
    fn single_quoted_literal(alternative: &str) -> Option<&str> {
        let bytes = alternative.as_bytes();
        if bytes.len() < 2 || bytes[0] != b'\'' || bytes[bytes.len() - 1] != b'\'' {
            return None;
        }

        let literal = &alternative[1..alternative.len() - 1];
        if literal.is_empty() || literal.contains('\'') || literal.contains('\\') {
            return None;
        }

        Some(literal)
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

    /// Whether `sample` uses `literal` as a token rather than as a substring of
    /// a longer word or operator: `'or'` does not match the `or` in `for`, and
    /// `'='` does not match one half of `==`.
    fn sample_uses_literal(sample: &str, literal: &str) -> bool {
        let Some(first) = literal.chars().next() else {
            return false;
        };
        let last = literal.chars().last().unwrap_or(first);
        let left_class = token_class(first);
        let right_class = token_class(last);

        let mut search_from = 0;
        while let Some(offset) = sample[search_from..].find(literal) {
            let start = search_from + offset;
            let end = start + literal.len();
            let before = sample[..start].chars().next_back();
            let after = sample[end..].chars().next();

            let left_ok = match left_class {
                Some(class) => before.is_none_or(|c| token_class(c) != Some(class)),
                None => true,
            };
            let right_ok = match right_class {
                Some(class) => after.is_none_or(|c| token_class(c) != Some(class)),
                None => true,
            };

            if left_ok && right_ok {
                return true;
            }

            let step = sample[start..].chars().next().map_or(1, char::len_utf8);
            search_from = start + step;
        }

        false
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

    fn parses(source: &str) -> Result<(), Error> {
        let tokens = Lexer::tokenize(source)?;
        redblue::parser::parse(tokens)?;
        Ok(())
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

    /// Every disagreement between `document`, [`SPECS`] and the built front end.
    fn problems(document: &str, specs: &[Spec]) -> Vec<String> {
        let productions = documented_productions(document);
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
                }
            }

            for source in spec.accepted {
                if let Err(error) = parses(source) {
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
            // every other production's literal alternatives must each be
            // exercised by an accepted or refused sample.
            if production.name != "keywords" {
                let samples: Vec<&str> = spec
                    .accepted
                    .iter()
                    .chain(spec.refused.iter())
                    .copied()
                    .collect();

                for alternative in top_level_alternatives(&production.rhs) {
                    let Some(literal) = single_quoted_literal(alternative) else {
                        continue;
                    };

                    if !samples
                        .iter()
                        .any(|sample| sample_uses_literal(sample, literal))
                    {
                        problems.push(format!(
                            "`{}` documents the alternative `'{}'` in {} but no sample exercises it",
                            production.name, literal, production.section
                        ));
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

        problems
    }

    // ---------------------------------------------------------------------------
    // Tests
    // ---------------------------------------------------------------------------

    #[test]
    fn every_grammar_production_has_a_sample_or_a_not_implemented_marker() {
        let productions = documented_productions(GRAMMAR);
        assert!(
            productions.len() >= 80,
            "the grammar parser found only {} productions; it should find every EBNF rule in \
         docs/GRAMMAR.md",
            productions.len()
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

        assert!(
            checked >= 20,
            "only {} Not Implemented sample(s) were checked; the guard is not reading the table",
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

        let problems = problems(&doctored, SPECS);
        assert!(
            problems
                .iter()
                .any(|problem| problem.contains("add_op") && problem.contains("Not Implemented")),
            "a Not Implemented marker on a production that parses must be reported, got: {:?}",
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
        entry.refused = &["say 1 + 2\n"];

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
}
