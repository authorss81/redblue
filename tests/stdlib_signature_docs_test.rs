//! The standard-library signature tables in `SPEC.md`, `README.md` and
//! `docs/GRAMMAR.md` promise that a reader can copy a call out of a document
//! and it will reach the function it names, with arguments in the order the
//! document writes them.
//!
//! Two drifts this file was written for, both real before it existed:
//!
//! - `SPEC.md` documented `files.open("data.rb")` and `files.close(file)` in
//!   its `finally` section. Neither is a member the language holds: `files`
//!   has `read`, `write`, `append`, …, and `module_has_member("files", "open")`
//!   is `false`, so a reader who copied the cleanup example got
//!   `Module 'files' has no function 'open'`.
//! - `SPEC.md`'s literals block wrote `set person to record { … }` after the
//!   parser stopped reading the `record` prefix. The block was parked in
//!   `tests/doc_blocks_known_fail.txt` so the doc harness stayed green, and a
//!   known-fail entry is easy to mistake for a documented refusal rather than
//!   a promise gone stale.
//!
//! The guards below read the three documents and the stdlib's own
//! [`redblue::stdlib::MODULE_MEMBERS`] table — the same table both engines
//! enforce a dotted call against — so a document cannot name a member the
//! language does not have, and a member the language has cannot go unwritten
//! in either normative document. The parameter-order test reads each documented
//! call spelling and its result comment out of `SPEC.md`, executes the spelling
//! the document writes, and executes its mirror image, so a check that only ran
//! an order the test assumed would no longer pass a flipped document.

use std::fs;
use std::process::Command;

use redblue::run_source_value;
use redblue::stdlib;

/// The three documents that write stdlib call spellings.
///
/// `PHILOSOPHY.md` and `HANDOUT.md` are excluded deliberately: they explain the
/// design and carry whole programs, not the member-by-member signature tables
/// this file checks. `tests/doc_blocks_test.rs` executes their blocks.
const DOCS: &[(&str, &str)] = &[
    ("SPEC.md", include_str!("../SPEC.md")),
    ("README.md", include_str!("../README.md")),
    ("docs/GRAMMAR.md", include_str!("../docs/GRAMMAR.md")),
];

/// Every `module.member(` occurrence in `text` whose receiver is a stdlib
/// module, as `(module, member)` pairs.
///
/// A receiver that is not a stdlib module is skipped, not rejected: `xs.map(f)`
/// and `numbers.map(double)` in the prose are calls on a value or a
/// program-bound name, and the rule a documented stdlib module is held to does
/// not apply to them.
///
/// A member must be followed by optional spaces or tabs and then `(`, so a name
/// mentioned in prose (`files.read`, the path function) is not mistaken for a
/// signature; only a call spelling counts. The scanner works on bytes, and a
/// name only counts as a receiver when it begins a whole identifier run: a
/// byte preceded by an identifier character or a UTF-8 continuation byte is
/// the tail of a longer name (`caféfiles`, `文件files`), never a module the
/// document wrote on its own.
fn documented_stdlib_calls(text: &str) -> Vec<(String, String)> {
    let bytes = text.as_bytes();
    let is_ident = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let mut calls = Vec::new();
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index].is_ascii_alphabetic() || bytes[index] == b'_' {
            // An identifier run only starts here when the byte before it is
            // neither part of an identifier nor the continuation byte of a
            // multi-byte character. Otherwise the ASCII tail of a non-ASCII
            // name (`caféfiles`, `文件files`) must not be read as a receiver:
            // advancing past it keeps `files` from becoming a stdlib module.
            let at_run_start =
                index == 0 || !(is_ident(bytes[index - 1]) || (bytes[index - 1] & 0xC0) == 0x80);
            let module_start = index;
            while index < bytes.len() && is_ident(bytes[index]) {
                index += 1;
            }
            if !at_run_start {
                continue;
            }
            if index < bytes.len() && bytes[index] == b'.' {
                let dot = index;
                let mut member = dot + 1;
                if member < bytes.len()
                    && (bytes[member].is_ascii_alphabetic() || bytes[member] == b'_')
                {
                    let member_start = member;
                    while member < bytes.len() && is_ident(bytes[member]) {
                        member += 1;
                    }
                    let mut after = member;
                    while after < bytes.len() && (bytes[after] == b' ' || bytes[after] == b'\t') {
                        after += 1;
                    }
                    if after < bytes.len() && bytes[after] == b'(' {
                        let module = &text[module_start..dot];
                        let member = &text[member_start..member];
                        if stdlib::is_module(module) {
                            calls.push((module.to_string(), member.to_string()));
                        }
                    }
                    index = member;
                    continue;
                }
            }
            continue;
        }
        index += 1;
    }
    calls
}

/// Checks that every documented stdlib call names a member the language
/// actually reaches, returning how many calls were checked.
///
/// The bar is the engine's own: `module_has_member` says the member is on the
/// module's published surface, and the `<module>_<member>` pair is either a
/// flat-backed member (`module_member_name`) or a registered builtin
/// (`is_builtin`). A member named in one of those and not the other would be
/// accepted by the analyzer and answer `Unknown function` at the call, which is
/// exactly the promise failure a signature table is read to avoid.
fn check_documented_members(docs: &[(&str, &str)]) -> Result<usize, Vec<String>> {
    let mut checked = 0;
    let mut problems = Vec::new();
    for (name, text) in docs {
        for (module, member) in documented_stdlib_calls(text) {
            checked += 1;
            let qualified = format!("{module}_{member}");
            if !stdlib::module_has_member(&module, &member) {
                problems.push(format!(
                    "{name}: `{module}.{member}` is written as a call, but \
                     `{module}` has no member `{member}` in MODULE_MEMBERS"
                ));
            } else if stdlib::module_member_name(&qualified).is_none()
                && !stdlib::is_builtin(&qualified)
            {
                problems.push(format!(
                    "{name}: `{module}.{member}` is listed in MODULE_MEMBERS but \
                     no builtin `{qualified}` answers it"
                ));
            }
        }
    }
    if problems.is_empty() {
        Ok(checked)
    } else {
        Err(problems)
    }
}

/// Checks that every member of every stdlib module is written as a call in
/// `doc`, returning how many members were checked.
///
/// `MODULE_MEMBERS` is the whole of the member surface, aliases included, so
/// this walks what the language offers rather than what the document happens to
/// mention: a member added to the table without a line in either normative
/// document fails here on the next check.
///
/// The calls are read with [`documented_stdlib_calls`], the same scanner
/// [`check_documented_members`] uses, so whitespace before `(` means the same
/// thing to both guards.
fn check_every_member_documented_in(doc: &str, doc_name: &str) -> Result<usize, Vec<String>> {
    let documented = documented_stdlib_calls(doc);
    let mut checked = 0;
    let mut missing = Vec::new();
    for (module, members) in stdlib::MODULE_MEMBERS {
        for member in *members {
            checked += 1;
            let call = format!("{module}.{member}(");
            if !documented.iter().any(|(found_module, found_member)| {
                found_module == module && found_member == member
            }) {
                missing.push(format!(
                    "{doc_name} never writes `{call}…)`: the member is in \
                     MODULE_MEMBERS but a reader of {doc_name} cannot find it"
                ));
            }
        }
    }
    if missing.is_empty() {
        Ok(checked)
    } else {
        Err(missing)
    }
}

// ============================================================ documented calls

/// Every `module.member(` the three documents write must be a member the
/// language reaches, on both the flat-backed path and the registered one.
#[test]
fn edge_every_documented_dotted_call_names_a_reachable_stdlib_member() {
    match check_documented_members(DOCS) {
        Ok(checked) => assert!(
            checked > 300,
            "the scanner checked only {checked} documented calls across the three \
             documents, which is too few to be reading the signature tables"
        ),
        Err(problems) => panic!(
            "{} documented call(s) name a member the language does not hold:\n{}",
            problems.len(),
            problems.join("\n")
        ),
    }
}

/// The guard has teeth: a synthetic document that names `files.open` is
/// refused, and the refusal names the spelling so a reader can find it.
///
/// `files.open` is the spelling `SPEC.md` actually carried before this phase,
/// and `module_has_member("files", "open")` is false.
#[test]
fn edge_a_document_naming_a_ghost_member_is_rejected() {
    let synthetic = [(
        "synthetic.md",
        r#"try
    set file to might fail files.open("data.rb")
finally
    say "done"
end"#,
    )];
    let problems = check_documented_members(&synthetic)
        .expect_err("a document naming a member files does not hold must be refused");
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("files.open")),
        "the refusal should name `files.open`, got: {problems:?}"
    );
    assert!(
        !stdlib::module_has_member("files", "open"),
        "this test pins the reason: files has no member open"
    );

    // A member that exists is accepted, so the guard is about the member and
    // not about the document being synthetic.
    let valid = [("synthetic.md", r#"files.read("data.rb")"#)];
    let checked = check_documented_members(&valid).expect("files.read is a real member");
    assert_eq!(checked, 1, "one documented call should be checked");
}

/// A receiver that is not a stdlib module is prose about a value, not a
/// signature. `xs.map(f)` and `numbers.map(double)` are in the documents and
/// must not be read as module members.
#[test]
fn edge_a_receiver_that_is_not_a_stdlib_module_is_not_a_member_call() {
    let text = "set doubled to xs.map(f) and numbers.map(double) and c.add(\"x\")";
    assert!(
        documented_stdlib_calls(text).is_empty(),
        "only stdlib module receivers are checked, got: {:?}",
        documented_stdlib_calls(text)
    );

    // The stdlib spellings beside them are read.
    let calls = documented_stdlib_calls(r#"list.map(xs, f) and text.split(x, y)"#);
    assert_eq!(
        calls,
        vec![
            ("list".to_string(), "map".to_string()),
            ("text".to_string(), "split".to_string()),
        ]
    );
}

/// Every member of every stdlib module is written as a call in both normative
/// documents. A member the language offers but neither document spells is a
/// name a reader cannot find.
#[test]
fn edge_every_stdlib_member_is_documented_in_spec_and_readme() {
    for (doc_name, doc) in DOCS {
        if *doc_name == "docs/GRAMMAR.md" {
            continue;
        }
        match check_every_member_documented_in(doc, doc_name) {
            Ok(checked) => assert!(
                checked > 150,
                "{doc_name} checked only {checked} members, too few to be the \
                 whole MODULE_MEMBERS table"
            ),
            Err(missing) => panic!(
                "{doc_name} is missing {} stdlib member signature(s):\n{}",
                missing.len(),
                missing.join("\n")
            ),
        }
    }
}

/// The guard has teeth: a document that documents no members is refused and
/// the refusal names one of the members it lacks.
#[test]
fn edge_a_document_missing_a_member_signature_is_rejected() {
    let missing = check_every_member_documented_in("no stdlib calls here", "empty.md")
        .expect_err("a document with no member signatures must be refused");
    assert!(
        missing
            .iter()
            .any(|problem| problem.contains("text.split(")),
        "the refusal should name a missing member signature, got: {missing:?}"
    );
    assert!(
        missing.len() > 150,
        "the whole table should be reported missing, got {} problems",
        missing.len()
    );
}

/// The scanner reads bytes, not characters: a non-ASCII receiver in prose must
/// not be split into an ASCII suffix that happens to look like a stdlib module.
///
/// The suffix cases matter most: `caféfiles.read("a")` and `文件files.read("a")`
/// end in the exact spelling of `files.read`, and a byte scanner that starts a
/// new identifier run after any non-ASCII byte would read them as calls on
/// `files` that the document never wrote.
#[test]
fn edge_non_ascii_receiver_is_not_mistaken_for_a_stdlib_module() {
    let text = "café.map(f) and 文件.read(\"a\") and naïve.map(g)";
    assert!(
        documented_stdlib_calls(text).is_empty(),
        "non-ASCII receivers are values, not stdlib modules, got: {:?}",
        documented_stdlib_calls(text)
    );
    for sample in [
        "caféfiles.read(\"a\")",
        "文件files.read(\"a\")",
        "naïvefiles.write(\"a\", \"b\")",
    ] {
        assert!(
            documented_stdlib_calls(sample).is_empty(),
            "an ASCII suffix of a non-ASCII receiver is not a stdlib module, \
             `{sample}` got: {:?}",
            documented_stdlib_calls(sample)
        );
    }
    assert_eq!(
        documented_stdlib_calls("files.read(\"a\")"),
        vec![("files".to_string(), "read".to_string())],
        "the scanner still reads an ASCII stdlib call beside non-ASCII prose"
    );
}

/// Spaces or tabs between a member name and `(` are still a call spelling, and
/// a ghost member written that way is refused rather than skipped.
#[test]
fn edge_whitespace_before_parenthesis_is_still_checked() {
    let calls = documented_stdlib_calls("files.open (\"data.rb\")");
    assert_eq!(
        calls,
        vec![("files".to_string(), "open".to_string())],
        "whitespace before `(` must not hide a documented call"
    );
    let result = check_documented_members(&[("synthetic.md", "files.open (\"data.rb\")")]);
    assert!(
        result.is_err(),
        "a ghost member followed by whitespace and `(` must be refused"
    );
    let problems = result.unwrap_err();
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("files.open")),
        "the refusal should name `files.open`, got: {problems:?}"
    );
}

/// Member names are case-sensitive: an upper-case spelling is not the builtin
/// and must be refused by name, while a non-stdlib module receiver is ignored.
#[test]
fn edge_case_drift_in_a_member_name_is_refused() {
    assert!(
        documented_stdlib_calls("Files.read(\"data.rb\")").is_empty(),
        "a capitalised module name is not a stdlib module"
    );
    let result = check_documented_members(&[("synthetic.md", "files.READ(\"data.rb\")")]);
    assert!(
        result.is_err(),
        "an upper-case member spelling must not silently resolve to a builtin"
    );
    let problems = result.unwrap_err();
    assert!(
        problems
            .iter()
            .any(|problem| problem.contains("files.READ")),
        "the refusal should name `files.READ`, got: {problems:?}"
    );
}

// ============================================================ parameter order

/// Runs `source` and returns what it answered, as text.
fn answer(source: &str) -> String {
    let value = run_source_value(source)
        .unwrap_or_else(|error| panic!("`{source}` must answer, got: {error}"));
    format!("{value}")
}

/// A call spelling read out of a document, with the result comment written
/// beside it.
struct DocumentedCall {
    source: String,
    result: Option<String>,
}

/// Reads the first `module.member(...)` spelling in `doc` and the `// …` result
/// comment on the same line.
///
/// The scan stops at the matching `)` and ignores parentheses inside a quoted
/// string, so `regex.replace("a(b", "b", "c")` is read whole. Reading the
/// spelling out of the document is what makes the order test a check of the
/// document: a row that hardcoded `text.contains("abc", "b")` would keep
/// passing after `SPEC.md` wrote `text.contains("b", "abc")`.
fn documented_call(doc: &str, module: &str, member: &str) -> Option<DocumentedCall> {
    let needle = format!("{module}.{member}(");
    let start = doc.find(&needle)?;
    let open = start + needle.len() - 1;
    let bytes = doc.as_bytes();
    let mut index = open + 1;
    let mut in_text = false;
    let mut escaped = false;
    let mut close = None;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_text {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_text = false;
            }
        } else if byte == b'"' {
            in_text = true;
        } else if byte == b')' {
            close = Some(index);
            break;
        }
        index += 1;
    }
    let close = close?;
    let source = doc[start..=close].to_string();
    let result = doc[close + 1..]
        .lines()
        .next()
        .and_then(|rest| rest.find("//").map(|at| rest[at + 2..].trim().to_string()))
        .filter(|result| !result.is_empty());
    Some(DocumentedCall { source, result })
}

/// The top-level arguments of a call spelling, without the surrounding
/// parentheses, with a leading `by` keyword removed.
fn call_arguments(call: &str) -> Vec<String> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut in_text = false;
    let mut escaped = false;
    let mut started = false;
    for character in call.chars() {
        if !started {
            started = character == '(';
            continue;
        }
        if in_text {
            current.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_text = false;
            }
            continue;
        }
        match character {
            '"' => {
                in_text = true;
                current.push(character);
            }
            '(' | '[' | '{' => {
                depth += 1;
                current.push(character);
            }
            ')' | ']' | '}' if depth > 0 => {
                depth -= 1;
                current.push(character);
            }
            ')' => break,
            ',' if depth == 0 => {
                arguments.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(character),
        }
    }
    if !current.trim().is_empty() {
        arguments.push(current.trim().to_string());
    }
    arguments
        .into_iter()
        .map(|argument| {
            let argument = argument.trim();
            argument
                .strip_prefix("by ")
                .map(str::trim)
                .unwrap_or(argument)
                .to_string()
        })
        .collect()
}

/// The parameter order the documents write is `target, pattern` (the text or
/// list first, the thing looked for second), and swapping the two answers
/// something different.
///
/// Each row reads the call spelling out of `SPEC.md`, asserts its first two
/// arguments are the documented target and pattern in that order, executes the
/// spelling the document writes, and checks it against the result comment the
/// document writes beside it. A document that flipped to
/// `text.split(separator, text)` or `regex.replace(pattern, target, replacement)`
/// therefore fails on the argument order, and one that flipped the order and
/// the comment together fails on the executed answer. The mirror row is what
/// proves the first argument is the haystack and the second the needle.
#[test]
fn edge_documented_parameter_order_is_target_then_pattern() {
    let spec = include_str!("../SPEC.md");
    let rows: [(&str, &str, &str, &str, &str, &str); 9] = [
        (
            "text",
            "contains",
            r#""abc""#,
            r#""b""#,
            r#"text.contains("b", "abc")"#,
            "no",
        ),
        (
            "text",
            "starts_with",
            r#""abc""#,
            r#""ab""#,
            r#"text.starts_with("ab", "abc")"#,
            "no",
        ),
        (
            "text",
            "ends_with",
            r#""abc""#,
            r#""bc""#,
            r#"text.ends_with("bc", "abc")"#,
            "no",
        ),
        (
            "text",
            "index_of",
            r#""a1b22c""#,
            r#""b""#,
            r#"text.index_of("b", "a1b22c")"#,
            "nothing",
        ),
        (
            "text",
            "last_index_of",
            r#""a1b22c""#,
            r#""b""#,
            r#"text.last_index_of("b", "a1b22c")"#,
            "nothing",
        ),
        (
            "text",
            "count",
            r#""banana""#,
            r#""a""#,
            r#"text.count("a", "banana")"#,
            "0",
        ),
        (
            "text",
            "replace",
            r#""a-b""#,
            r#""-""#,
            r#"text.replace("-", "a-b", "+")"#,
            "-",
        ),
        (
            "text",
            "split",
            r#""a,b,c""#,
            r#"",""#,
            r#"text.split(",", "a,b,c")"#,
            "[,]",
        ),
        (
            "regex",
            "replace",
            r#""id=42""#,
            r#""id=([0-9]+)""#,
            r#"regex.replace("id=([0-9]+)", "id=42", "user")"#,
            "id=([0-9]+)",
        ),
    ];

    for (module, member, haystack, needle, swapped, swapped_answer) in rows {
        let documented = documented_call(spec, module, member).unwrap_or_else(|| {
            panic!("SPEC.md never writes a `{module}.{member}(…)` call spelling")
        });
        let arguments = call_arguments(&documented.source);
        assert_eq!(
            arguments.first().map(String::as_str),
            Some(haystack),
            "`{}` should take the target first, got {:?}",
            documented.source,
            arguments
        );
        assert_eq!(
            arguments.get(1).map(String::as_str),
            Some(needle),
            "`{}` should take the pattern second, got {:?}",
            documented.source,
            arguments
        );
        let documented_answer = documented.result.as_deref().unwrap_or_else(|| {
            panic!(
                "`{}` has no `// …` result comment in SPEC.md",
                documented.source
            )
        });
        let documented_answer = documented_answer.replace('"', "");
        assert_eq!(
            answer(&documented.source),
            documented_answer,
            "`{}` should answer the result its document writes",
            documented.source
        );
        assert_eq!(
            answer(swapped),
            swapped_answer,
            "`{swapped}` should answer the swapped result, so the first argument \
             is the target and the second the pattern"
        );
        assert_ne!(
            documented_answer, swapped_answer,
            "`{}` and `{swapped}` answer the same thing, so this row cannot tell \
             the argument order apart",
            documented.source
        );
    }
}

/// `call_arguments` splits only top-level arguments: commas inside nested
/// lists, records or calls stay in their argument, and a leading `by ` keyword
/// is removed while quoted text is left alone.
#[test]
fn edge_call_arguments_keep_nested_arguments_and_strip_leading_by() {
    assert_eq!(
        call_arguments(r#"list.map([1, 2, {name: "a,b", values: [3, 4]}], to (x) give back x)"#),
        vec![
            r#"[1, 2, {name: "a,b", values: [3, 4]}]"#.to_string(),
            "to (x) give back x".to_string(),
        ],
        "nested list/record arguments must stay whole with their commas intact"
    );
    assert_eq!(
        call_arguments(r#"group(items, by "key")"#),
        vec!["items".to_string(), r#""key""#.to_string()],
        "a `by ` prefix must be stripped from an argument"
    );
    assert_eq!(
        call_arguments(r#"f("by value", by "by key")"#),
        vec![r#""by value""#.to_string(), r#""by key""#.to_string()],
        "only a leading unquoted `by ` prefix is stripped"
    );
}

/// `documented_call` ignores parentheses inside quoted strings, honours
/// backslash-escaped quotes, and refuses an unterminated quoted argument
/// instead of inventing a closing parenthesis.
#[test]
fn edge_documented_call_handles_escaped_quotes_and_refuses_unterminated_strings() {
    let doc = "Use `text.replace(\"a\\\"b\", \"b\", \"c\")` // \"a\\\"c\"\n";
    let documented = documented_call(doc, "text", "replace")
        .expect("an escaped quote inside a documented string must not end the scan early");
    assert_eq!(
        documented.source, r#"text.replace("a\"b", "b", "c")"#,
        "the scan must stop at the closing parenthesis after the quoted arguments"
    );
    assert_eq!(
        documented.result.as_deref(),
        Some(r#""a\"c""#),
        "the result comment on the call's line must be read"
    );

    let unterminated = "Use `text.replace(\"a)b, b` with no closing quote\n";
    assert!(
        documented_call(unterminated, "text", "replace").is_none(),
        "an unterminated quoted argument must not be read as a complete call"
    );
}

/// A documented call given an argument of the wrong kind is refused, by name,
/// rather than answered with something invented.
///
/// The failure channel for the stdlib surface: every call above must be able to
/// fail, and the refusal has to name the function so a reader knows which
/// documented signature was misused.
#[test]
fn edge_documented_stdlib_calls_refuse_a_bad_argument_by_name() {
    for (source, name) in [
        (r#"text.contains(1, "a")"#, "contains"),
        (r#"text.split("abc", 1)"#, "split"),
        (r#"text.replace("a", 1, "b")"#, "replace"),
        (r#"text.index_of(1, "a")"#, "index_of"),
        (r#"text.count("abc", 1)"#, "count"),
        ("text.join([1], 2)", "join"),
        (r#"regex.capture("a", 1, 1)"#, "capture"),
        (r#"list.map("not a list", to (x) give back x)"#, "map"),
    ] {
        let error = match run_source_value(source) {
            Ok(value) => panic!("`{source}` must be refused, got: {value}"),
            Err(error) => error,
        };
        let message = error.message().to_string();
        assert!(
            message.contains(name),
            "`{source}` should name `{name}` in its refusal, got: {message}"
        );
        assert!(
            !message.contains("Unknown function"),
            "`{source}` names a documented member, so its refusal must not say \
             `Unknown function`: {message}"
        );
    }
}

// ============================================================ the repaired block

/// The literals block in `SPEC.md` no longer writes `record { … }`, and the
/// doc-block harness records it as a program that runs instead of a known
/// failure.
///
/// A known-fail entry is how a stale example stays green: the block failed for
/// a reason nobody read, and the entry recorded the failure as if it were the
/// documented outcome. The record literal is `{ name: "Alice", age: 30 }`; the
/// refusal catalogue later in `SPEC.md` still names `record { … }` on purpose,
/// so this test asserts the block, not the whole file, is clean.
#[test]
fn edge_the_spec_literals_block_runs_and_is_not_a_known_failure() {
    let spec = include_str!("../SPEC.md");
    let runs = include_str!("doc_blocks_runs.txt");
    let known_fail = include_str!("doc_blocks_known_fail.txt");

    assert!(
        runs.lines().any(|line| line.trim() == "SPEC.md:91"),
        "SPEC.md:91 is the literals block and now exits 0, so it must be listed \
         in doc_blocks_runs.txt"
    );
    assert!(
        !known_fail
            .lines()
            .any(|line| line.split('\t').next().map(str::trim) == Some("SPEC.md:91")),
        "SPEC.md:91 must no longer be recorded as a known failure"
    );
    assert!(
        spec.contains("set person to { name: \"Alice\", age: 30 }"),
        "the literals block should write the record literal without a `record` \
         prefix"
    );

    // The refusal catalogue is a different block and keeps the spelling: it
    // documents that `set Point to record { … }` is still refused.
    let refusal_count = spec.matches("record {").count();
    assert!(
        refusal_count >= 2,
        "the declaration-refusal catalogue should still name the `record {{` \
         spelling, found {refusal_count} occurrence(s)"
    );
}

// ============================================================ grammar drift

/// `docs/GRAMMAR.md` documents `isnt`, `&&` and `||` as refused alternatives:
/// each spelling is marked `NOT IMPLEMENTED` on the line immediately above its
/// production, the note names the alternate spelling a reader should write,
/// the production lists the spelling the note marks, and the language really
/// refuses it.
///
/// The conformance suite in `tests/keyword_reservation_test.rs` requires a
/// refused alternative to be carried by its production together with a note
/// naming it. Pinning the note to the line above the production here, and
/// requiring the note to name both the refused spelling and the recommended
/// one, keeps the two files telling a reader the same thing. The recommended
/// spelling is checked too, so the note always tells the reader what to write
/// instead.
#[test]
fn edge_grammar_partial_operators_are_marked_and_refused() {
    let grammar = include_str!("../docs/GRAMMAR.md");
    let lines: Vec<&str> = grammar.lines().collect();
    for (production, spelling, recommended, source) in [
        ("neq_op", "isnt", "is not", "say 1 isnt 2"),
        ("and_op", "&&", "and", "say yes && no"),
        ("or_op", "||", "or", "say yes || no"),
    ] {
        let position = lines
            .iter()
            .position(|line| {
                line.trim_start()
                    .strip_prefix(production)
                    .is_some_and(|rest| {
                        !rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                            && rest.trim_start().starts_with('=')
                    })
            })
            .unwrap_or_else(|| panic!("docs/GRAMMAR.md has no `{production}` production"));
        assert!(
            position > 0,
            "the `{production}` production needs a note line above it"
        );
        let note = lines[position - 1];
        assert!(
            note.contains("NOT IMPLEMENTED"),
            "the line above `{production}` should mark it NOT IMPLEMENTED, got: {note}"
        );
        assert!(
            note.contains(spelling),
            "the note above `{production}` should name `{spelling}`, got: {note}"
        );
        assert!(
            note.contains(recommended),
            "the note above `{production}` should name the alternate spelling \
             `{recommended}`, got: {note}"
        );
        assert!(
            lines[position].contains(spelling),
            "the `{production}` production must carry the refused alternative \
             `{spelling}` its note names, got: {}",
            lines[position]
        );
        assert!(
            run_source_value(source).is_err(),
            "`{source}` is marked NOT IMPLEMENTED, so it must be refused"
        );
    }

    // The same invariant across the whole document, not only the three rows
    // above: every partial note of the form
    // `// NOT IMPLEMENTED (partial): the `<spelling>` spelling is not read`
    // must sit above a production that lists `<spelling>` so the refused
    // conformance sample exercises a literal the grammar documents.
    let mut partial_notes = 0;
    for (index, line) in lines.iter().enumerate() {
        let Some(note) = line
            .trim_start()
            .strip_prefix("// NOT IMPLEMENTED (partial): the `")
        else {
            continue;
        };
        let spelling = note.split('`').next().unwrap_or_default();
        assert!(
            !spelling.is_empty(),
            "the partial note at docs/GRAMMAR.md:{} names no spelling: {line}",
            index + 1
        );
        let production = lines.get(index + 1).unwrap_or_else(|| {
            panic!(
                "the partial note at docs/GRAMMAR.md:{} has no production beneath it",
                index + 1
            )
        });
        assert!(
            production.contains(spelling),
            "docs/GRAMMAR.md:{} marks `{spelling}` NOT IMPLEMENTED but the \
             production beneath it does not list the spelling its refused \
             sample exercises: {production}",
            index + 1
        );
        partial_notes += 1;
    }
    assert!(
        partial_notes >= 3,
        "docs/GRAMMAR.md should carry the three partial operator notes, found \
         {partial_notes}"
    );
}

// ============================================================ finally ordering

/// The body of the ```redblue block whose opening fence is at 1-based `line`.
fn redblue_block_at(text: &str, line: usize) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let fence = lines.get(line.checked_sub(1)?)?;
    if !fence.trim_start().starts_with("```redblue") {
        return None;
    }
    let body = lines
        .get(line..)?
        .iter()
        .take_while(|candidate| !candidate.trim_start().starts_with("```"))
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    Some(body)
}

/// The `finally` block in `SPEC.md` prints its cleanup **before** the uncaught
/// failure is reported, and the two lines are the ones the document writes.
///
/// The doc-block harness records only the first line of stderr, so it cannot
/// see that the cleanup ran at all. This executes the block the document
/// writes, with stdout and stderr on one file so their order is observable,
/// and pins the ordering the prose and the output block promise.
#[test]
fn edge_spec_finally_cleanup_prints_before_the_uncaught_failure() {
    let spec = include_str!("../SPEC.md");
    let block = redblue_block_at(spec, 1209)
        .unwrap_or_else(|| panic!("SPEC.md:1209 must open a ```redblue block"));
    assert_eq!(
        block,
        "try\n    set size to 1 + \"a\"\nfinally\n    print \"closing what was opened\\n\"\nend",
        "SPEC.md:1209 is not the finally block this test executes"
    );

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let scratch = root.join("target/tmp/finally-output");
    let _ = fs::remove_dir_all(&scratch);
    fs::create_dir_all(&scratch).unwrap_or_else(|error| panic!("{}: {error}", scratch.display()));
    let program = scratch.join("finally.rb");
    fs::write(&program, format!("{block}\n"))
        .unwrap_or_else(|error| panic!("{}: {error}", program.display()));
    let log = scratch.join("combined.txt");
    let log_file =
        fs::File::create(&log).unwrap_or_else(|error| panic!("{}: {error}", log.display()));

    let status = Command::new(env!("CARGO_BIN_EXE_rb"))
        .arg("run")
        .arg(&program)
        .current_dir(&scratch)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::from(
            log_file
                .try_clone()
                .unwrap_or_else(|error| panic!("{}: {error}", log.display())),
        ))
        .stderr(std::process::Stdio::from(log_file))
        .status()
        .unwrap_or_else(|error| panic!("rb run {}: {error}", program.display()));

    let combined =
        fs::read_to_string(&log).unwrap_or_else(|error| panic!("{}: {error}", log.display()));
    let _ = fs::remove_file(&program);
    let _ = fs::remove_file(&log);

    assert!(!status.success(), "the block must fail: {combined}");
    let cleanup = "closing what was opened";
    let failure = "Error: RuntimeError: Cannot add non-numbers";
    let cleanup_at = combined.find(cleanup).unwrap_or_else(|| {
        panic!("the `finally` must print `{cleanup}` before the failure, got: {combined}")
    });
    let failure_at = combined
        .find(failure)
        .unwrap_or_else(|| panic!("the uncaught failure must be `{failure}`, got: {combined}"));
    assert!(
        cleanup_at < failure_at,
        "the `finally` must print its cleanup before the failure is reported, got: {combined}"
    );
    assert_eq!(
        combined.lines().next().map(str::trim),
        Some(cleanup),
        "the cleanup should be the first line the block prints, got: {combined}"
    );
}
